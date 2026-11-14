//! Session command requests; admission only enqueues fixed records.
//! Variable capture/submission and guarded publication run at loop collection.
use super::*;
use crate::{
    event_trace::DeferredOwner,
    ext::{
        command::{self, Effect, Effects},
        host::{Host, Report},
    },
    worker::{UiReceiver, WorkerJob},
};
use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

pub(super) const QUEUE_LIMIT: usize = 32;
const RETIRED_LIMIT: usize = 2 * QUEUE_LIMIT;
const BUDGET: Duration = Duration::from_millis(50);

enum Loading {
    Manifests(WorkerJob<Vec<Result<crate::ext::manifest::Verified, String>>>),
    Selecting(WorkerJob<crate::ext::manifest::Verified>),
    Artifacts {
        verified: crate::ext::manifest::Verified,
        namespace: &'static str,
        job: WorkerJob<Vec<pere_ext::Prepared>>,
    },
    Installing(WorkerJob<()>),
}

impl Loading {
    fn cancel(&self) {
        match self {
            Self::Manifests(job) => job.cancel(),
            Self::Selecting(job) => job.cancel(),
            Self::Artifacts { job, .. } => job.cancel(),
            Self::Installing(job) => job.cancel(),
        }
    }
}

#[derive(Clone)]
struct Request {
    command: ViewCommand,
    export: keymap::registry::GuestExport,
    window: window::WindowRef,
    buffer: buffer_store::BufferId,
    snapshot: cell_map::Snapshot,
    outline: u64,
    epoch: u64,
    owner: DeferredOwner,
    #[cfg(test)]
    native: bool,
    #[cfg(test)]
    admitted_at: Instant,
}
#[cfg(test)]
#[derive(Clone, Debug, serde::Serialize)]
pub(in crate::tui) struct Sample {
    command: &'static str,
    adoption_ns: Option<u64>,
    stop_overrun_ns: Option<u64>,
    run_ns: Option<u64>,
}
struct Active {
    request: Request,
    witness: cell_map::Witness,
    point: Option<cell_map::Hit>,
    outline: u64,
    job: Option<WorkerJob<Result<Effects, crate::ext::call::GuestError>>>,
    stage: Option<preparation::StageSlot>,
    effects: Option<Arc<Effects>>,
}
pub(in crate::tui) struct GuestCommands {
    pub(in crate::tui) host: Arc<Host>,
    reports: UiReceiver<Report>,
    report_ready: Arc<AtomicBool>,
    queue: VecDeque<Request>,
    active: Option<Active>,
    epoch: u64,
    ticket: u64,
    pub(in crate::tui) refused: u64,
    notice: bool,
    directories: Vec<PathBuf>,
    cache: Result<PathBuf, String>,
    installed_namespaces: Vec<&'static str>,
    loading: Option<Loading>,
    retired_active: Option<Active>,
    retired_loading: Option<Loading>,
    retired_requests: Vec<Request>,
    retirement_full: bool,
    #[cfg(test)]
    pub(in crate::tui) submissions: usize,
    #[cfg(test)]
    pub(in crate::tui) adoptions: usize,
    #[cfg(test)]
    pub(in crate::tui) samples: Vec<Sample>,
}
impl Default for GuestCommands {
    fn default() -> Self {
        Self::new(Vec::new(), Err("No extension cache configured".into()))
    }
}
impl GuestCommands {
    #[cfg(test)]
    pub(in crate::tui) fn wait_ready_for_test(&mut self) {
        if let Some(active) = self.active.as_mut() {
            if let Some(job) = active.job.as_mut() {
                job.wait_ready();
            }
            if let Some(stage) = active.stage.as_mut() {
                stage.wait_ready();
            }
        }
    }
    pub(in crate::tui) fn new(directories: Vec<PathBuf>, cache: Result<PathBuf, String>) -> Self {
        let (host, reports) = Host::new(pere_ext::Pool::DEFAULT);
        let report_ready = host.report_signal();
        Self {
            host,
            reports,
            report_ready,
            queue: VecDeque::with_capacity(QUEUE_LIMIT),
            active: None,
            epoch: 0,
            ticket: 0,
            refused: 0,
            notice: false,
            installed_namespaces: Vec::with_capacity(directories.len()),
            directories,
            cache,
            loading: None,
            retired_active: None,
            retired_loading: None,
            retired_requests: Vec::with_capacity(RETIRED_LIMIT),
            retirement_full: false,
            #[cfg(test)]
            submissions: 0,
            #[cfg(test)]
            adoptions: 0,
            #[cfg(test)]
            samples: Vec::with_capacity(1024),
        }
    }
    pub(in crate::tui) fn pending(&self) -> bool {
        self.active.is_some() || !self.queue.is_empty() || self.loading.is_some()
    }
    fn pending_command(&self) -> Option<ViewCommand> {
        self.active
            .as_ref()
            .map(|active| active.request.command)
            .or_else(|| self.queue.front().map(|request| request.command))
    }
    fn cancel(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        if let Some(active) = self.active.take() {
            if let Some(job) = &active.job {
                job.cancel();
            }
            if let Some(stage) = &active.stage {
                stage.cancel();
            }
            debug_assert!(self.retired_active.is_none());
            self.retired_active = Some(active);
        }
        while self.retired_requests.len() < RETIRED_LIMIT {
            let Some(request) = self.queue.pop_front() else {
                break;
            };
            self.retired_requests.push(request);
        }
        self.retirement_full = !self.queue.is_empty();
        if let Some(loading) = self.loading.take() {
            loading.cancel();
            debug_assert!(self.retired_loading.is_none());
            self.retired_loading = Some(loading);
        }
    }
    fn enqueue(&mut self, request: Request) {
        if self
            .active
            .as_ref()
            .map(|active| &active.request)
            .or_else(|| self.queue.front())
            .is_some_and(|pending| {
                pending.command != request.command
                    || pending.window != request.window
                    || pending.buffer != request.buffer
                    || pending.snapshot != request.snapshot
                    || pending.outline != request.outline
            })
        {
            self.cancel();
        }
        if self.retirement_full || self.queue.len() == QUEUE_LIMIT {
            self.refused += 1;
            self.notice = true;
            return;
        }
        self.queue.push_back(Request {
            epoch: self.epoch,
            ..request
        });
    }
    fn current(active: &Active, runtime: &SessionRuntime) -> bool {
        let nav = &runtime.navigation;
        nav.selected_window_ref() == active.request.window
            && nav.selected_id == Some(active.request.buffer)
            && nav.selected_view().shared_fresh()
            && nav
                .selected_view()
                .command_witness(active.request.buffer)
                .as_ref()
                == Some(&active.witness)
            && nav.selected_view().underlying_point() == active.point
            && nav.selected_view().command_outline_generation() == active.outline
    }
    fn publish(&mut self, runtime: &mut SessionRuntime, effects: &Effects, request: &Request) {
        if effects.dropped_messages != 0 {
            self.refused += u64::from(effects.dropped_messages);
            runtime.messages.push_error(format!(
                "Extension command message arena exhausted: {} messages dropped",
                effects.dropped_messages,
            ));
        }
        #[cfg(not(test))]
        let _ = request;
        #[cfg(test)]
        if self.samples.len() < 1024 {
            self.samples.push(Sample {
                command: request.command.identity().short,
                adoption_ns: Some(request.admitted_at.elapsed().as_nanos() as u64),
                stop_overrun_ns: None,
                run_ns: None,
            });
        }
        for effect in &effects.effects {
            if let Effect::Message {
                first,
                count,
                level,
            } = *effect
            {
                let text = effects.messages[first as usize..(first + count) as usize].to_owned();
                match level {
                    1 => runtime.messages.push_warning(text.clone()),
                    2 => runtime.messages.push_error(text.clone()),
                    _ => runtime.messages.push(text.clone()),
                }
                runtime.messages.mark_echo_logged(&text);
                runtime.navigation.echo(text);
            }
        }
        runtime.frame.display.redraw.request();
        #[cfg(test)]
        {
            self.adoptions += 1;
        }
    }
    fn collect(&mut self, runtime: &mut SessionRuntime) {
        if !self.pending()
            && !self.notice
            && !self.report_ready.load(Ordering::Acquire)
            && self.retired_active.is_none()
            && self.retired_loading.is_none()
            && self.retired_requests.is_empty()
        {
            return;
        }
        self.retire_cancelled();
        if self.report_ready.swap(false, Ordering::AcqRel) {
            while let Ok(report) = self.reports.try_recv() {
                runtime.messages.push_extension_report(report);
            }
        }
        if std::mem::take(&mut self.notice) {
            runtime
                .navigation
                .echo("Extension command queue is full".into());
            runtime.frame.display.redraw.request();
        }
        if self.active.is_none()
            && !self.queue.is_empty()
            && !self.directories.is_empty()
            && !self.installed_namespaces.contains(
                &self
                    .queue
                    .front()
                    .unwrap()
                    .command
                    .identity()
                    .namespace
                    .segments()[0],
            )
        {
            let request = self.queue.front().cloned().unwrap();
            let _owner = request.owner.enter();
            match self.collect_installation(request.command) {
                Ok(true) => {}
                Ok(false) => return,
                Err(error) => {
                    runtime.messages.push_error(error.clone());
                    runtime.navigation.echo(error);
                    runtime.frame.display.redraw.request();
                    self.cancel();
                    self.loading = None;
                    return;
                }
            }
        }
        if let Some(mut active) = self.active.take() {
            if active.request.epoch != self.epoch || !Self::current(&active, runtime) {
                self.active = Some(active);
                self.cancel();
                self.retire_cancelled();
                return;
            }
            let _owner = active.request.owner.enter();
            if active.stage.is_some() {
                if !active.stage.as_ref().unwrap().result_ready() {
                    self.active = Some(active);
                    return;
                }
                match runtime
                    .navigation
                    .selected_view_mut()
                    .command_poll_stage(&mut active.stage)
                {
                    preparation::StageStep::Installed { done: true } => {
                        self.publish(
                            runtime,
                            active.effects.as_ref().expect("transaction effects"),
                            &active.request,
                        );
                    }
                    preparation::StageStep::Failed => {
                        runtime
                            .messages
                            .push_error("Extension command preparation failed".into());
                    }
                    preparation::StageStep::Superseded => {
                        self.cancel();
                    }
                    _ => {
                        self.active = Some(active);
                        return;
                    }
                }
            } else if let Some(job) = &active.job {
                if !job.result_ready() {
                    self.active = Some(active);
                    return;
                }
                match job.poll() {
                    Some(Ok(Ok(effects))) => {
                        // The raw source authority rejects boundaries introduced
                        // by byte-preserving display sanitation as well.
                        if effects.effects.iter().any(|effect| matches!(effect,
                            Effect::MovePoint { byte, .. } if !runtime.navigation.selected_view().command_accepts_byte(*byte as usize))) {
                            runtime.messages.push_error("Extension command returned an invalid source point".into());
                            self.cancel();
                            return;
                        }
                        let effects = Arc::new(effects);
                        active.stage = runtime
                            .navigation
                            .selected_view_mut()
                            .command_stage(effects.clone());
                        active.job = None;
                        if active.stage.is_some() {
                            active.effects = Some(effects);
                            self.active = Some(active);
                            return;
                        }
                        let view = runtime.navigation.selected_view_mut();
                        for mark in view.command_apply(&effects) {
                            view.command_push_mark(mark);
                        }
                        self.publish(runtime, &effects, &active.request);
                    }
                    Some(Ok(Err(error))) => {
                        #[cfg(test)]
                        if let Some(timing) = error.timing {
                            if let (Some(stopped), Some(deadline)) =
                                (timing.stopped, timing.deadline)
                            {
                                if self.samples.len() < 1024 {
                                    self.samples.push(Sample {
                                        command: active.request.command.identity().short,
                                        adoption_ns: None,
                                        stop_overrun_ns: Some(
                                            stopped.saturating_duration_since(deadline).as_nanos()
                                                as u64,
                                        ),
                                        run_ns: Some(
                                            stopped.duration_since(timing.started).as_nanos()
                                                as u64,
                                        ),
                                    });
                                }
                            }
                        }
                        let message = error.to_string();
                        if !error.kind.is_fault() {
                            runtime.messages.push_error(message.clone());
                        }
                        runtime.messages.mark_echo_logged(&message);
                        runtime.navigation.echo(message);
                        runtime.frame.display.redraw.request();
                        self.cancel();
                    }
                    Some(Err(error)) => {
                        runtime.messages.push_error(error.clone());
                        runtime.messages.mark_echo_logged(&error);
                        runtime.navigation.echo(error);
                        runtime.frame.display.redraw.request();
                        self.cancel();
                    }
                    None => {
                        self.active = Some(active);
                        return;
                    }
                }
            }
        }
        if runtime.navigation.staging() || runtime.input_waits() {
            return;
        }
        let Some(request) = self.queue.pop_front() else {
            return;
        };
        if request.window != runtime.navigation.selected_window_ref()
            || runtime.navigation.selected_id != Some(request.buffer)
            || runtime
                .navigation
                .selected_view()
                .command_witness(request.buffer)
                .is_none_or(|witness| witness.snapshot != request.snapshot)
            || runtime
                .navigation
                .selected_view()
                .command_outline_generation()
                != request.outline
        {
            self.cancel();
            return;
        }
        let _owner = request.owner.enter();
        let input = match runtime
            .navigation
            .selected_view()
            .command_input(self.ticket.wrapping_add(1), 1)
        {
            Ok(input) => input,
            Err(error) => {
                self.refused += 1;
                runtime.navigation.echo(error.to_owned());
                runtime.frame.display.redraw.request();
                self.cancel();
                return;
            }
        };
        self.ticket = self.ticket.wrapping_add(1);
        let witness = runtime
            .navigation
            .selected_view()
            .command_witness(request.buffer)
            .expect("captured source witness");
        let point = runtime.navigation.selected_view().underlying_point();
        let outline = runtime
            .navigation
            .selected_view()
            .command_outline_generation();
        let host = self.host.clone();
        let name = request.command.identity();
        let namespace = name.namespace.segments()[0];
        let call = name.short;
        let export = request.export;
        #[cfg(test)]
        let native = request.native;
        let job = WorkerJob::spawn_waking("Extension command", move |permit| {
            // One component per namespace, exposing command/run. Future
            // registrars must not silently reinterpret another export handle.
            if export.component != 0 || export.function != 0 {
                return Err("Unknown extension command export reference".into());
            }
            let snapshot = input(permit)?;
            #[cfg(test)]
            if native {
                return command::tests::native(call, &snapshot, permit).map(Ok);
            }
            let extension = host
                .installed_extension(namespace)
                .ok_or("Extension command component is not installed")?;
            Ok(command::run(
                &host, &extension, call, &snapshot, BUDGET, permit,
            ))
        });
        #[cfg(test)]
        {
            self.submissions += 1;
        }
        self.active = Some(Active {
            request,
            witness,
            point,
            outline,
            job: Some(job),
            stage: None,
            effects: None,
        });
    }

    fn retire_cancelled(&mut self) {
        if self.retired_active.is_none()
            && self.retired_loading.is_none()
            && self.retired_requests.is_empty()
        {
            return;
        }
        let active = self.retired_active.take();
        let loading = self.retired_loading.take();
        let requests = std::mem::replace(
            &mut self.retired_requests,
            Vec::with_capacity(RETIRED_LIMIT),
        );
        let queued = self
            .retirement_full
            .then(|| std::mem::replace(&mut self.queue, VecDeque::with_capacity(QUEUE_LIMIT)));
        self.retirement_full = false;
        let owner = active
            .as_ref()
            .map(|active| active.request.owner)
            .or_else(|| requests.first().map(|request| request.owner))
            .unwrap_or_default();
        let _owner = owner.enter();
        drop(entry_view::Retired::new((
            active, loading, requests, queued,
        )));
    }

    fn collect_installation(&mut self, command: ViewCommand) -> Result<bool, String> {
        let name = command.identity();
        let namespace = name.namespace.segments()[0];
        let Some(loading) = self.loading.take() else {
            self.loading = Some(Loading::Manifests(crate::ext::manifest::on_trigger(
                self.directories.clone(),
            )));
            return Ok(false);
        };
        match loading {
            Loading::Manifests(job) if job.result_ready() => {
                let results = job.poll().expect("ready manifest job")?;
                let qualified = name.render(crate::command_name::NameDisplay::Qualified);
                self.loading = Some(Loading::Selecting(WorkerJob::spawn_waking(
                    "Extension command selection",
                    move |permit| {
                        let mut selected = None;
                        for result in results {
                            permit.check()?;
                            let verified = result?;
                            if verified.manifest.namespace() != namespace {
                                continue;
                            }
                            if selected.is_some() {
                                return Err("Duplicate extension command namespace".into());
                            }
                            let declared = verified.manifest.capabilities().iter().any(|capability|
                        matches!(capability, crate::ext::manifest::Capability::Command { name, .. } if *name == qualified));
                            if !declared {
                                return Err("Extension command is absent from its manifest".into());
                            }
                            selected = Some(verified);
                        }
                        selected
                            .ok_or_else(|| "Extension command namespace is not configured".into())
                    },
                )));
                Ok(false)
            }
            Loading::Selecting(job) if job.result_ready() => {
                let verified = job.poll().expect("ready command metadata")?;
                let cache = Arc::new(pere_ext::ArtifactCache::new(self.cache.clone()?));
                let requests = vec![verified.request()];
                let job =
                    crate::ext::prepare(self.host.clone(), cache, crate::ext::compiler(), requests);
                self.loading = Some(Loading::Artifacts {
                    verified,
                    namespace,
                    job,
                });
                Ok(false)
            }
            Loading::Artifacts {
                verified,
                namespace,
                job,
            } if job.result_ready() => {
                let prepared = job.poll().expect("ready artifact job")?;
                let artifact = match prepared.into_iter().next() {
                    Some(pere_ext::Prepared::Ready { artifact, .. }) => artifact,
                    Some(
                        pere_ext::Prepared::Declined(error) | pere_ext::Prepared::Failed(error),
                    ) => return Err(error),
                    _ => return Err("Extension command preparation was cancelled".into()),
                };
                let host = self.host.clone();
                self.loading = Some(Loading::Installing(WorkerJob::spawn_waking(
                    "Extension install",
                    move |permit| {
                        verified
                            .install(&host, permit, namespace, artifact)
                            .map_err(|error| error.to_string())?;
                        Ok(())
                    },
                )));
                Ok(false)
            }
            Loading::Installing(job) if job.result_ready() => {
                job.poll().expect("ready install job")?;
                self.installed_namespaces.push(namespace);
                Ok(true)
            }
            pending => {
                self.loading = Some(pending);
                Ok(false)
            }
        }
    }
}

pub(in crate::tui) fn enqueue(
    runtime: &mut SessionRuntime,
    command: ViewCommand,
    export: keymap::registry::GuestExport,
) -> Executed {
    let Some(buffer) = runtime.navigation.selected_id else {
        return Ok(Some(Continue));
    };
    let request = Request {
        command,
        export,
        window: runtime.navigation.selected_window_ref(),
        buffer,
        snapshot: runtime
            .navigation
            .selected_view()
            .command_witness(buffer)
            .expect("command source witness")
            .snapshot,
        outline: runtime
            .navigation
            .selected_view()
            .command_outline_generation(),
        epoch: 0,
        owner: DeferredOwner::current(),
        #[cfg(test)]
        native: false,
        #[cfg(test)]
        admitted_at: Instant::now(),
    };
    runtime
        .extensions
        .as_mut()
        .expect("session extension owner")
        .enqueue(request);
    Ok(Some(Continue))
}

#[cfg(test)]
pub(in crate::tui) fn enqueue_native(
    runtime: &mut SessionRuntime,
    command: ViewCommand,
) -> Executed {
    let buffer = runtime
        .navigation
        .selected_id
        .expect("native fixture buffer");
    let request = Request {
        command,
        export: keymap::registry::GuestExport {
            component: 0,
            function: 0,
        },
        window: runtime.navigation.selected_window_ref(),
        buffer,
        snapshot: runtime
            .navigation
            .selected_view()
            .command_witness(buffer)
            .expect("command source witness")
            .snapshot,
        outline: runtime
            .navigation
            .selected_view()
            .command_outline_generation(),
        epoch: 0,
        owner: DeferredOwner::current(),
        native: true,
        admitted_at: Instant::now(),
    };
    runtime.extensions.as_mut().unwrap().enqueue(request);
    Ok(Some(Continue))
}

#[cfg(test)]
pub(in crate::tui) mod tests;

pub(in crate::tui) fn collect(runtime: &mut SessionRuntime) {
    let mut commands = runtime.extensions.take().expect("session extension owner");
    commands.collect(runtime);
    runtime.extensions = Some(commands);
}

pub(in crate::tui) fn intentional_input(runtime: &mut SessionRuntime, event: &Event) {
    let Some(commands) = runtime.extensions.as_ref() else {
        return;
    };
    let Some(pending) = commands.pending_command() else {
        return;
    };
    let repeated = match event {
        Event::Key(key) if key.kind != KeyEventKind::Release => {
            runtime.frame.input.keymap.resolve_single(*key) == keymap::Resolution::Command(pending)
        }
        Event::Mouse(mouse) if matches!(mouse.kind, MouseEventKind::Moved) => return,
        Event::FocusGained | Event::FocusLost => return,
        _ => false,
    };
    if !repeated {
        runtime.extensions.as_mut().unwrap().cancel();
    }
}

pub(in crate::tui) fn admitted(runtime: &mut SessionRuntime, command: ViewCommand) {
    let Some(commands) = runtime.extensions.as_mut() else {
        return;
    };
    if commands
        .pending_command()
        .is_some_and(|pending| pending != command)
    {
        commands.cancel();
    }
}
