//! Multiwindow preparation within the existing pending-visit owner.
use super::super::buffer_store::RuntimeId;
use super::super::entry_view::Retired;
use super::super::window::WindowRef;
use super::*;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Mutex,
};
type PreparedReturns = Retired<Vec<Result<PreparedBuffer, String>>>;

#[derive(Clone)]
struct TargetStamp {
    key: BufferKey,
    runtime: Option<RuntimeId>,
    resource: Option<Arc<crate::resource::ResourceData>>,
    validate_disk: bool,
}
struct KillWindow {
    reference: WindowRef,
    runtime: RuntimeId,
    incarnation: Option<u64>,
    size: (usize, usize),
    history: Vec<FileMark>,
    mark: Option<FileMark>,
    target: Option<TargetStamp>,
    result: Option<Result<PreparedBuffer, String>>,
    notice: Option<String>,
}
struct Group {
    indices: Vec<usize>,
    job: Option<WorkerJob<PreparedReturns>>,
    ready: Arc<AtomicBool>,
    due: std::time::Instant,
}
struct Completion {
    ready: Arc<AtomicBool>,
    armed: Arc<AtomicBool>,
}
impl Drop for Completion {
    fn drop(&mut self) {
        self.ready.store(true, Ordering::Release);
        self.armed.store(true, Ordering::Release);
    }
}
impl Group {
    fn restore(
        index: usize,
        armed: &Arc<AtomicBool>,
        label: &'static str,
        prepared: &mut PreparedBuffer,
        request: (WindowRef, (usize, usize), FileMark),
    ) -> Self {
        let (reference, (width, height), mark) = request;
        let create = prepared.view.capture_return_window();
        let publish = prepared.publish.clone();
        Self::new(vec![index], armed, label, move |permit| {
            let result = create(width, height, reference, mark, permit).map(|mut view| {
                view.publish = publish;
                view
            });
            Ok(Retired::new(vec![result]))
        })
    }

    fn new(
        indices: Vec<usize>,
        armed: &Arc<AtomicBool>,
        label: &'static str,
        work: impl FnOnce(&WorkerPermit) -> Result<PreparedReturns, String> + Send + 'static,
    ) -> Self {
        let ready = Arc::new(AtomicBool::new(false));
        let completed = Completion {
            ready: ready.clone(),
            armed: armed.clone(),
        };
        let due = std::time::Instant::now() + crate::worker::OPEN_DEADLINE;
        let job = WorkerJob::spawn_waking(label, move |permit| {
            let result = work(permit);
            drop(completed);
            result
        });
        Self {
            indices,
            job: Some(job),
            ready,
            due,
        }
    }
}
struct Pending {
    origin: RuntimeId,
    resource: Arc<crate::resource::ResourceData>,
    windows: Vec<KillWindow>,
    jobs: Vec<Group>,
    emergencies: bool,
    armed: Arc<AtomicBool>,
    due: Option<std::time::Instant>,
}
pub(in crate::tui) struct KillVisit {
    pending: Mutex<Option<Retired<Pending>>>,
    #[cfg(test)]
    ready: Mutex<Option<Opened>>,
}
pub(in crate::tui) struct KillPrepared {
    origin: RuntimeId,
    resource: Arc<crate::resource::ResourceData>,
    windows: Retired<Vec<KillWindow>>,
}
impl KillPrepared {
    fn origin_current(&self, nav: &Navigation) -> bool {
        self.windows
            .first()
            .is_some_and(|window| nav.selected == window.reference)
            && nav
                .displayed_identity
                .as_ref()
                .and_then(ProviderIdentity::runtime)
                == Some(self.origin)
            && nav
                .store
                .resource_data(self.origin.buffer)
                .is_some_and(|resource| Arc::ptr_eq(&resource, &self.resource))
    }
}

pub(super) enum KillProgress {
    Retry(Box<Visit>),
    Done(Vec<String>),
    Empty(Vec<String>),
    Superseded,
}

impl KillVisit {
    #[cfg(test)]
    pub(in crate::tui) fn fail_for_test(&mut self, key: &BufferKey) {
        let state: &mut Pending = self.pending.get_mut().unwrap().as_mut().unwrap();
        let group = state
            .jobs
            .iter_mut()
            .find(|group| state.windows[group.indices[0]].target.as_ref().unwrap().key == *key)
            .unwrap();
        *group = Group::new(
            std::mem::take(&mut group.indices),
            &state.armed,
            "Fail window return",
            |_| Err("injected restoration failure".to_owned()),
        );
    }

    #[cfg(test)]
    pub(in crate::tui) fn hold_for_test(&mut self, key: &BufferKey) -> std::sync::mpsc::Sender<()> {
        let state: &mut Pending = self.pending.get_mut().unwrap().as_mut().unwrap();
        let group = state
            .jobs
            .iter_mut()
            .find(|group| state.windows[group.indices[0]].target.as_ref().unwrap().key == *key)
            .unwrap();
        let previous = group.job.take().unwrap();
        let (release, wait) = std::sync::mpsc::channel();
        *group = Group::new(
            std::mem::take(&mut group.indices),
            &state.armed,
            "Hold window return",
            move |permit| {
                wait.recv()
                    .map_err(|_| "test hold disconnected".to_owned())?;
                loop {
                    permit.check()?;
                    if let Some(result) = previous.poll() {
                        return result;
                    }
                    std::thread::yield_now();
                }
            },
        );
        release
    }

    pub(in crate::tui) fn poll(&self) -> Option<Result<Opened, String>> {
        #[cfg(test)]
        if let Some(ready) = self.ready.lock().unwrap().take() {
            return Some(Ok(ready));
        }
        let mut slot = self.pending.lock().unwrap();
        let state: &mut Pending = slot.as_mut()?;
        let now = std::time::Instant::now();
        if !state.armed.swap(false, Ordering::AcqRel) && state.due.is_some_and(|due| now < due) {
            return None;
        }
        for group in &mut state.jobs {
            if group.job.is_none() {
                continue;
            }
            if !group.ready.load(Ordering::Acquire) && now < group.due {
                continue;
            }
            let result = match group.job.as_ref().and_then(WorkerJob::poll) {
                Some(result) => result,
                None if now >= group.due => {
                    group.job.as_ref().unwrap().cancel();
                    Err("Window return timed out".to_owned())
                }
                None => {
                    // The completion hook precedes the shared result enqueue.
                    // Retain readiness until the actual result is collected.
                    state.armed.store(true, Ordering::Release);
                    continue;
                }
            };
            group.job = None;
            match result {
                Ok(results) => {
                    for (index, result) in group.indices.iter().copied().zip(results.into_inner()) {
                        state.windows[index].result = Some(result);
                    }
                }
                Err(error) => {
                    for &index in &group.indices {
                        state.windows[index].result = Some(Err(error.clone()));
                    }
                }
            }
        }
        state.due = state
            .jobs
            .iter()
            .filter(|group| group.job.is_some())
            .map(|group| group.due)
            .min();
        if state.due.is_some() {
            return None;
        }
        if !state.emergencies {
            state.emergencies = true;
            if let Some(base) = state
                .windows
                .iter()
                .position(|window| matches!(window.result, Some(Ok(_))))
            {
                let target = state.windows[base].target.clone().unwrap();
                let default_mark = state.windows[base].mark.clone().unwrap();
                for index in 0..state.windows.len() {
                    if matches!(state.windows[index].result, Some(Ok(_))) {
                        continue;
                    }
                    let window = &mut state.windows[index];
                    if let Some(Err(error)) = window.result.take() {
                        if let Some(mark) = &window.mark {
                            window.notice = Some(format!(
                                "Window {} fallback: {}: {error}",
                                window.reference.window.slot(),
                                display_home_path(&mark.path)
                            ));
                        }
                    }
                    let mark = window
                        .history
                        .iter()
                        .find(|saved| marks_key(saved, &target.key))
                        .cloned()
                        .unwrap_or_else(|| default_mark.clone());
                    window.mark = Some(mark.clone());
                    window.target = Some(target.clone());
                    let (reference, (width, height)) = (window.reference, window.size);
                    let prepared = state.windows[base]
                        .result
                        .as_mut()
                        .unwrap()
                        .as_mut()
                        .unwrap();
                    let group = Group::restore(
                        index,
                        &state.armed,
                        "Window fallback",
                        prepared,
                        (reference, (width, height), mark),
                    );
                    state.due = Some(state.due.map_or(group.due, |due| due.min(group.due)));
                    state.jobs.push(group);
                }
                if state.jobs.iter().any(|group| group.job.is_some()) {
                    return None;
                }
            }
        }
        let state = slot.take().unwrap().into_inner();
        Some(Ok(Opened::Kill(Box::new(KillPrepared {
            origin: state.origin,
            resource: state.resource,
            windows: Retired::new(state.windows),
        }))))
    }

    #[cfg(test)]
    pub(in crate::tui) fn wait_ready(&self) {
        loop {
            if let Some(result) = self.poll() {
                *self.ready.lock().unwrap() = Some(result.expect("kill preparation outcome"));
                return;
            }
            std::thread::yield_now();
        }
    }
}

impl Drop for KillVisit {
    fn drop(&mut self) {
        if let Some(state) = self
            .pending
            .get_mut()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
        {
            for group in &state.jobs {
                if let Some(job) = &group.job {
                    job.cancel();
                }
            }
        }
    }
}

fn previous(nav: &Navigation, state: &WindowState, here: &BufferKey) -> Option<FileMark> {
    let start = state.window_buffers.neighbour(true, Some(here))?;
    let entries: Vec<_> = state.window_buffers.iter().collect();
    (0..entries.len())
        .map(|offset| entries[(start + offset) % entries.len()])
        .find(|saved| !marks_key(saved, here) && nav.return_target_live(saved))
        .cloned()
}

impl Navigation {
    pub(super) fn settle_window_kill(
        &mut self,
        mut prepared: KillPrepared,
        size: super::super::ScreenSize,
    ) -> KillProgress {
        self.poll_source_returns();
        if !prepared.origin_current(self) {
            return KillProgress::Superseded;
        }
        // A newly attached incarnation also participates before the kill commits.
        if self.attached_windows.iter().any(|(reference, window)| {
            window.state.selected_id == Some(prepared.origin.buffer)
                && !prepared.windows.iter().any(|capture| {
                    capture.reference == *reference
                        && capture.runtime == window.runtime()
                        && capture.incarnation == Some(window.attachment.incarnation())
                })
        }) {
            return KillProgress::Retry(Box::new(
                self.prepare_window_kill(size.width, size.height),
            ));
        }
        let mut retry = false;
        for window in prepared.windows.iter_mut() {
            if matches!(window.result, Some(Ok(_)))
                && !self.kill_target_current(window.target.as_ref().unwrap())
            {
                window.result = Some(Err(
                    "Previous buffer changed while preparing the return".to_owned()
                ));
                retry = true;
            }
        }
        let mut jobs = Vec::new();
        let armed = Arc::new(AtomicBool::new(true));
        for (index, window) in prepared.windows.iter_mut().enumerate() {
            let desired = if index == 0 {
                (size.width, size.height)
            } else {
                self.attached_windows
                    .get(&window.reference)
                    .map_or(window.size, windows::AttachedWindow::fitted)
            };
            if desired == window.size {
                continue;
            }
            window.size = desired;
            let Some(Ok(mut ready)) = window.result.take() else {
                retry = true;
                continue;
            };
            let mark = windows::AttachedWindow::view_location(&ready.view);
            jobs.push(Group::restore(
                index,
                &armed,
                "Window return resize",
                &mut ready,
                (window.reference, desired, mark),
            ));
            drop(Retired::new(ready));
            retry = true;
        }
        if retry {
            let saved = prepared.windows[0].mark.clone().unwrap();
            return KillProgress::Retry(Box::new(Visit::Pending(PendingVisit {
                origin: None,
                saved,
                route: Return::Kill,
                reload: None,
                job: SourceJob::Kill(Box::new(KillVisit {
                    pending: Mutex::new(Some(Retired::new(Pending {
                        origin: prepared.origin,
                        resource: prepared.resource,
                        windows: prepared.windows.into_inner(),
                        due: jobs.iter().map(|group| group.due).min(),
                        jobs,
                        armed,
                        emergencies: false,
                    }))),
                    #[cfg(test)]
                    ready: Mutex::new(None),
                })),
            })));
        }
        if prepared
            .windows
            .iter()
            .any(|window| !matches!(window.result, Some(Ok(_))))
        {
            let notices = prepared
                .windows
                .iter()
                .filter_map(|window| {
                    window.mark.as_ref().map(|mark| {
                        format!(
                            "Window {} fallback unavailable: {}",
                            window.reference.window.slot(),
                            display_home_path(&mark.path)
                        )
                    })
                })
                .collect();
            return KillProgress::Empty(notices);
        }
        match self.finish_window_kill(prepared) {
            Ok(notices) => KillProgress::Done(notices),
            Err(_) => KillProgress::Superseded,
        }
    }

    fn kill_target_current(&mut self, target: &TargetStamp) -> bool {
        let id = self.store.canonical(&target.key.clone().into());
        match target.runtime {
            Some(runtime) => {
                id == Some(runtime.buffer)
                    && self.store.is_active(runtime)
                    && target.resource.as_ref().is_some_and(|expected| {
                        self.store
                            .resource_data(runtime.buffer)
                            .is_some_and(|actual| Arc::ptr_eq(expected, &actual))
                    })
            }
            None => id.is_none(),
        }
    }

    fn take_kill_identity(
        &mut self,
        target: &TargetStamp,
        retire: bool,
    ) -> Option<ProviderIdentity> {
        let Some(runtime) = target.runtime else {
            return Some(ProviderIdentity::provisional(target.key.clone().into()));
        };
        if let Some(index) = self
            .buffers
            .buried
            .iter()
            .position(|entry| entry.buffer.runtime() == Some(runtime))
        {
            let entry = self.buffers.buried.remove(index);
            let (identity, mut view) = entry.buffer.split();
            if retire {
                view.mode_runtime_owner().retire_runtime();
            }
            view.view_mut().pause_highlighting();
            self.disposal.pending().views.push(view);
            return Some(identity);
        }
        self.attached_windows
            .values_mut()
            .find(|window| window.state.runtime == Some(runtime) && window.owner.is_some())
            .and_then(|window| window.owner.take())
    }

    fn admit_kill_view(&mut self, target: &TargetStamp, view: Buffer) -> OwnedBuffer {
        let changed = target
            .resource
            .as_ref()
            .is_some_and(|resource| !Arc::ptr_eq(resource, &view.resource_data()));
        let identity = self
            .take_kill_identity(target, changed)
            .expect("validated replacement provider is owned");
        if changed {
            let mode = view.major_mode();
            let registered = self
                .store
                .add_interpretation(target.runtime.unwrap().buffer, view, mode)
                .expect("replacement interpretation admission");
            drop(identity);
            self.admit_provider(Provider::Registered(registered))
        } else {
            self.admit_provider(Provider::join(identity, view))
        }
    }

    /// Commit only a complete prepared set. The runner handles the existing
    /// empty-window policy when no replacement survived preparation.
    pub(super) fn finish_window_kill(
        &mut self,
        mut prepared: KillPrepared,
    ) -> Result<Vec<String>, KillPrepared> {
        if !prepared.origin_current(self) {
            return Err(prepared);
        }
        let old_key = self.key();
        let mut peers = Vec::new();
        for window in prepared.windows.iter().skip(1) {
            if self
                .attached_windows
                .get(&window.reference)
                .is_some_and(|current| {
                    current.runtime() == window.runtime
                        && Some(current.attachment.incarnation()) == window.incarnation
                })
            {
                peers.push((
                    window.reference,
                    self.attached_windows.remove(&window.reference).unwrap(),
                ));
            }
        }
        let primary = &mut prepared.windows[0];
        let target = primary.target.clone().expect("prepared primary target");
        let view = primary
            .result
            .take()
            .unwrap()
            .unwrap_or_else(|_| unreachable!("primary fallback is prepared"))
            .publish();
        let provider = self.admit_kill_view(&target, view);
        let runtime = provider.runtime().unwrap();
        let mut admitted = HashMap::from([(target.key.clone(), runtime)]);
        self.switch_buffer(target.key, provider, Return::Kill.leave());
        let mut notices = Vec::new();
        if let Some(notice) = primary.notice.take() {
            notices.push(notice);
        }
        for mut fallback in prepared.windows.into_inner().into_iter().skip(1) {
            let Some(index) = peers
                .iter()
                .position(|(reference, _)| *reference == fallback.reference)
            else {
                drop(Retired::new(fallback));
                continue;
            };
            let (_, mut window) = peers.swap_remove(index);
            let target = fallback.target.take().unwrap();
            let view = fallback
                .result
                .take()
                .unwrap()
                .unwrap_or_else(|_| unreachable!("emergency fallback is prepared"))
                .publish();
            let (runtime, owner) = if let Some(runtime) = admitted.get(&target.key).copied() {
                (runtime, None)
            } else {
                let provider = self.admit_kill_view(&target, view);
                let runtime = provider.runtime().unwrap();
                let resource = provider.payload().resource_data();
                self.store
                    .admit_resource(runtime, resource)
                    .expect("prepared resource admission");
                self.store
                    .activate(runtime)
                    .expect("prepared interpretation admission");
                self.store
                    .set_canonical(runtime.buffer)
                    .expect("prepared canonical identity");
                let (identity, view) = provider.split();
                let attachment = self
                    .store
                    .attach_window(runtime)
                    .expect("prepared attachment");
                let mut old = std::mem::replace(&mut window.view, view);
                old.cancel_for_retirement();
                self.disposal.pending().views.push(old);
                window.attachment = attachment;
                window.owner = Some(identity);
                admitted.insert(target.key.clone(), runtime);
                self.finish_kill_window_state(&mut window, runtime, &old_key, &target.key);
                if let Some(notice) = fallback.notice {
                    notices.push(notice);
                }
                self.attached_windows.insert(fallback.reference, window);
                continue;
            };
            let attachment = self
                .store
                .attach_window(runtime)
                .expect("shared replacement attachment");
            let mut old = std::mem::replace(&mut window.view, view);
            old.cancel_for_retirement();
            self.disposal.pending().views.push(old);
            window.attachment = attachment;
            window.owner = owner;
            self.finish_kill_window_state(&mut window, runtime, &old_key, &target.key);
            if let Some(notice) = fallback.notice {
                notices.push(notice);
            }
            self.attached_windows.insert(fallback.reference, window);
        }
        self.release_unloaded_marks();
        Ok(notices)
    }

    fn finish_kill_window_state(
        &mut self,
        window: &mut windows::AttachedWindow,
        runtime: RuntimeId,
        killed: &BufferKey,
        shown: &BufferKey,
    ) {
        if let Some(mut alternate) = window.take_parked_view() {
            alternate.cancel_for_retirement();
            self.disposal.pending().views.push(alternate);
        }
        window.state.selected_id = Some(runtime.buffer);
        window.state.runtime = Some(runtime);
        window
            .state
            .file_history
            .retain(|mark| !marks_key(mark, killed));
        window.state.window_buffers.forget(killed);
        let mark = windows::AttachedWindow::view_location(&window.view);
        window
            .state
            .window_buffers
            .record(shown, Some(mark), None, true);
        window.view.mode_runtime_owner().resume_runtime();
    }

    fn return_factory(&mut self, target: &TargetStamp) -> Option<WindowPreparation> {
        let runtime = target.runtime?;
        if !self.store.is_active(runtime) {
            return None;
        }
        if let Some(window) = self
            .attached_windows
            .values_mut()
            .find(|window| window.state.runtime == Some(runtime))
        {
            return Some(window.view.capture_return_window());
        }
        self.buffers
            .buried
            .iter_mut()
            .find(|entry| entry.buffer.runtime() == Some(runtime))
            .map(|entry| entry.buffer.payload_mut().capture_return_window())
    }

    pub(super) fn prepare_window_kill(&mut self, width: usize, height: usize) -> Visit {
        let origin = self
            .displayed_identity
            .as_ref()
            .and_then(ProviderIdentity::runtime)
            .unwrap();
        let here = self.key();
        let resource = self.store.resource_data(origin.buffer).unwrap();
        let mut windows = vec![KillWindow {
            reference: self.selected,
            runtime: origin,
            incarnation: None,
            size: (width, height),
            history: self.window_buffers.iter().cloned().collect(),
            mark: previous(self, &self.primary, &here),
            target: None,
            result: None,
            notice: None,
        }];
        let mut peers: Vec<_> = self
            .attached_windows
            .iter()
            .filter(|(_, window)| window.state.selected_id == Some(origin.buffer))
            .map(|(reference, _)| *reference)
            .collect();
        peers.sort_by_key(|reference| reference.window.slot());
        for reference in peers {
            let window = &self.attached_windows[&reference];
            windows.push(KillWindow {
                reference,
                runtime: window.runtime(),
                incarnation: Some(window.attachment.incarnation()),
                size: window.fitted(),
                history: window.state.window_buffers.iter().cloned().collect(),
                mark: previous(self, &window.state, &here),
                target: None,
                result: None,
                notice: None,
            });
        }
        let saved = windows[0].mark.clone().expect("replacement was checked");
        let mut groups: HashMap<BufferKey, Vec<usize>> = HashMap::new();
        for (index, window) in windows.iter().enumerate() {
            if let Some(mark) = &window.mark {
                groups.entry(mark_key(mark)).or_default().push(index);
            }
        }
        let mut jobs = Vec::new();
        let armed = Arc::new(AtomicBool::new(true));
        for (key, indices) in groups {
            let runtime = self
                .store
                .canonical(&key.clone().into())
                .and_then(|id| self.store.active_runtime(id));
            let target = TargetStamp {
                resource: runtime.and_then(|runtime| self.store.resource_data(runtime.buffer)),
                key: key.clone(),
                runtime,
                validate_disk: runtime.is_some()
                    && !self
                        .attached_windows
                        .values()
                        .any(|window| window.state.runtime == runtime),
            };
            let mut factories = Vec::new();
            let mut requests = Vec::new();
            for &index in &indices {
                let window = &mut windows[index];
                window.target = Some(target.clone());
                factories.push(self.return_factory(&target));
                requests.push((window.reference, window.size, window.mark.clone().unwrap()));
            }
            let resume = if factories.iter().all(Option::is_none) {
                self.outstanding_source(&key)
                    .map(|receipt| resume_buried_source(receipt, ResumeTarget::Keep))
            } else {
                None
            };
            jobs.push(Group::new(
                indices,
                &armed,
                "Window return",
                move |permit| {
                    let factories = if let Some(resume) = &resume {
                        match resume.capture_return_windows(requests.len(), permit) {
                            Ok(factories) => factories.into_iter().map(Some).collect(),
                            Err(error) => {
                                return Ok(Retired::new(
                                    requests.iter().map(|_| Err(error.clone())).collect(),
                                ))
                            }
                        }
                    } else {
                        factories
                    };
                    if target
                        .resource
                        .as_ref()
                        .and_then(|resource| resource.authority.as_ref())
                        .is_some_and(|authority| authority.current() == Some(false))
                    {
                        return Ok(Retired::new(
                            requests
                                .iter()
                                .map(|_| Err("Previous resource is no longer current".to_owned()))
                                .collect(),
                        ));
                    }
                    let reload = target.validate_disk
                        && target.resource.as_ref().is_some_and(|resource| {
                            resource.backing_path.is_some()
                                && !super::super::async_open::captured_resource_is_usable(
                                    &FileLink {
                                        path: target.key.0.clone(),
                                        revision: target.key.1.clone(),
                                        line: None,
                                        search: None,
                                        column: None,
                                    },
                                    resource,
                                    permit,
                                )
                        });
                    let mut fresh = if target.runtime.is_none() || reload {
                        let mark = requests[0].2.clone();
                        let target = super::super::preview::Target {
                            key,
                            landing: Landing::Mark(mark),
                            text: None,
                            preparation: None,
                            search: None,
                        };
                        let (width, height) = requests[0].1;
                        match load_buffer(permit, &target, width, height, None) {
                            Ok(view) => Some(view),
                            Err(error) => {
                                return Ok(Retired::new(
                                    requests.iter().map(|_| Err(error.clone())).collect(),
                                ))
                            }
                        }
                    } else {
                        None
                    };
                    let mut results = Vec::with_capacity(requests.len());
                    for ((reference, (width, height), mark), factory) in
                        requests.into_iter().zip(factories)
                    {
                        let factory = fresh
                            .as_mut()
                            .map(Buffer::capture_return_window)
                            .or(factory);
                        let result = match factory {
                            Some(factory) => factory(width, height, reference, mark, permit),
                            None => {
                                Err("Previous buffer is still preparing or no longer available"
                                    .to_owned())
                            }
                        };
                        results.push(result);
                    }
                    Ok(Retired::new(results))
                },
            ));
        }
        Visit::Pending(PendingVisit {
            origin: None,
            saved,
            route: Return::Kill,
            reload: None,
            job: SourceJob::Kill(Box::new(KillVisit {
                pending: Mutex::new(Some(Retired::new(Pending {
                    origin,
                    resource,
                    windows,
                    due: jobs.iter().map(|group| group.due).min(),
                    jobs,
                    armed,
                    emergencies: false,
                }))),
                #[cfg(test)]
                ready: Mutex::new(None),
            })),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::window::{FrameId, WindowId};
    use crate::tui::ScreenSize;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    fn visit(nav: &mut Navigation) -> PendingVisit {
        let Visit::Pending(pending) = nav.prepare_window_kill(80, 24) else {
            panic!("shared kill must prepare");
        };
        pending
    }

    fn prepared(job: &KillVisit) -> KillPrepared {
        job.wait_ready();
        let Opened::Kill(prepared) = job.poll().unwrap().unwrap() else {
            panic!("expected prepared window set");
        };
        *prepared
    }

    #[test]
    fn both_admission_boundaries_reject_stale_origin_witnesses() {
        for finish in [false, true] {
            for mismatch in ["frame", "window", "runtime", "resource", "empty"] {
                let (_files, mut nav) = buffer_list::kill_fixture("origin-witness");
                let origin = nav.selected_id;
                let key = nav.key();
                let pending = visit(&mut nav);
                let SourceJob::Kill(job) = &pending.job else {
                    panic!("existing visit owns the batch");
                };
                let mut result = prepared(job);
                match mismatch {
                    "frame" => result.windows[0].reference.frame = FrameId(1),
                    "window" => result.windows[0].reference.window = WindowId::at(9),
                    "runtime" => {
                        let target = result.windows[1].target.as_ref().unwrap();
                        result.origin = target.runtime.unwrap();
                        result.resource = target.resource.as_ref().unwrap().clone();
                    }
                    "resource" => {
                        result.resource = crate::resource::ResourceData::new(
                            result.resource.bytes.to_vec(),
                            result.resource.revision.clone(),
                        );
                    }
                    "empty" => result.windows.clear(),
                    _ => unreachable!(),
                }
                if finish {
                    assert!(nav.finish_window_kill(result).is_err(), "{mismatch}");
                } else {
                    assert!(
                        matches!(
                            nav.settle_window_kill(
                                result,
                                ScreenSize {
                                    width: 80,
                                    height: 24
                                },
                            ),
                            KillProgress::Superseded
                        ),
                        "{mismatch}"
                    );
                }
                assert_eq!(nav.selected_id, origin);
                assert_eq!(nav.key(), key);
                assert!(nav.store.resource_snapshot(origin.unwrap()).is_some());
                assert!(nav
                    .attached_windows
                    .values()
                    .all(|peer| peer.state.selected_id == origin));
            }
        }
    }

    #[test]
    fn completion_gap_and_deadline_preserve_one_atomic_publication() {
        for (case, expired, queued) in [
            ("gap", false, false),
            ("queued-deadline", true, true),
            ("empty-deadline", true, false),
        ] {
            let (_files, mut nav) = buffer_list::kill_fixture(case);
            let origin = nav.selected_id;
            let mut pending = visit(&mut nav);
            let SourceJob::Kill(job) = &mut pending.job else {
                panic!("existing visit owns the batch");
            };
            let state: &mut Pending = job.pending.get_mut().unwrap().as_mut().unwrap();
            // Keep a successful peer queued for the empty-deadline fallback.
            let peer = state.jobs.iter_mut().find(|g| g.indices == [0]).unwrap();
            peer.job.as_mut().unwrap().wait_ready();
            let group = state.jobs.iter_mut().find(|g| g.indices == [1]).unwrap();
            let previous = group.job.take().unwrap();
            group.ready = Arc::new(AtomicBool::new(false));
            let completed = Completion {
                ready: group.ready.clone(),
                armed: state.armed.clone(),
            };
            let (arrived, gap) = mpsc::channel();
            let (release, wait) = mpsc::channel();
            let (cancelled, cancellation) = mpsc::channel();
            group.job = Some(WorkerJob::spawn_waking(
                "Kill publication gap",
                move |permit| {
                    let result = previous.wait_result();
                    drop(completed);
                    arrived.send(()).unwrap();
                    wait.recv().unwrap();
                    cancelled.send(permit.cancelled()).unwrap();
                    result
                },
            ));
            gap.recv_timeout(Duration::from_secs(5)).unwrap();
            for _ in 0..2 {
                assert!(job.poll().is_none());
                assert!(job
                    .pending
                    .lock()
                    .unwrap()
                    .as_ref()
                    .unwrap()
                    .armed
                    .load(Ordering::Acquire));
            }
            assert_eq!(nav.selected_id, origin);
            if !expired || queued {
                release.send(()).unwrap();
                assert!(!cancellation.recv_timeout(Duration::from_secs(5)).unwrap());
            }
            let state: &mut Pending = job.pending.get_mut().unwrap().as_mut().unwrap();
            let group = state.jobs.iter_mut().find(|g| g.indices == [1]).unwrap();
            if queued {
                group.job.as_mut().unwrap().wait_ready();
            }
            if expired {
                group.due = Instant::now();
                state.due = Some(group.due);
            }
            if expired && !queued {
                assert!(job.poll().is_none());
                let slot = job.pending.lock().unwrap();
                let state = slot.as_ref().unwrap();
                assert!(state
                    .jobs
                    .iter()
                    .find(|g| g.indices == [1])
                    .unwrap()
                    .job
                    .is_none());
                assert!(state.windows[1]
                    .notice
                    .as_ref()
                    .unwrap()
                    .contains("timed out"));
                drop(slot);
                release.send(()).unwrap();
                assert!(cancellation.recv_timeout(Duration::from_secs(5)).unwrap());
            }
            let result = prepared(job);
            let KillProgress::Done(notices) = nav.settle_window_kill(
                result,
                ScreenSize {
                    width: 80,
                    height: 24,
                },
            ) else {
                panic!("complete window set must publish");
            };
            assert_eq!(notices.len(), usize::from(expired && !queued));
            assert_ne!(nav.selected_id, origin);
            let peer = nav.attached_windows.values().next().unwrap();
            let expected = if expired && !queued { "a.org" } else { "c.org" };
            assert_eq!(
                nav.parked_key(peer).unwrap().0.file_name().unwrap(),
                expected
            );
            assert!(job.poll().is_none(), "a late result cannot publish twice");
        }
    }
}
