//! Keep fallible source loading and external preview tools off the UI thread.

use super::{display_home_path, navigation::Opened, FileLink, SourceMark, SourceView};
use crate::mode::MajorMode;
pub(crate) use crate::worker::{
    kill_child_groups, spawn_named, Ended, Latest, LatestWorker, WorkerJob, WorkerPermit,
};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, Mutex,
};

type SourceProvider = super::buffer_store::Provider<Box<SourceView>>;

/// Navigation retains the sole recovery route independently of a job's result
/// channel. The mutex only moves an envelope; preparation never holds it.
pub(super) struct SourceReceipt {
    pub key: super::navigation::BufferKey,
    pub runtime: Option<super::buffer_store::RuntimeId>,
    pub active: Option<super::buffer_store::RuntimeId>,
    resource: Arc<crate::resource::ResourceData>,
    slot: Mutex<Option<SourceProvider>>,
    ready: AtomicBool,
    wanted: AtomicBool,
    consumed: AtomicBool,
    epoch: AtomicU64,
    pending: Arc<AtomicBool>,
    notification: crate::wake::NotificationContext,
    #[cfg(test)]
    recover_probes: std::sync::atomic::AtomicUsize,
}

impl SourceReceipt {
    pub(super) fn new(
        view: SourceProvider,
        pending: Arc<AtomicBool>,
        active: Option<super::buffer_store::RuntimeId>,
    ) -> Arc<Self> {
        Arc::new(Self {
            key: view.mark_key(),
            runtime: view.runtime(),
            active,
            resource: view.resource.clone(),
            slot: Mutex::new(Some(view)),
            ready: AtomicBool::new(true),
            wanted: AtomicBool::new(false),
            consumed: AtomicBool::new(false),
            epoch: AtomicU64::new(0),
            pending,
            notification: crate::wake::NotificationContext::capture(),
            #[cfg(test)]
            recover_probes: std::sync::atomic::AtomicUsize::new(0),
        })
    }

    fn notify(&self) {
        self.pending.store(true, Ordering::Release);
        self.notification.publish(crate::wake::WORKER_RESULTS);
    }

    #[cfg(test)]
    pub(super) fn hold_for_test(self: &Arc<Self>) -> SourceReturn {
        SourceReturn {
            receipt: self.clone(),
            view: self.take(),
        }
    }
    #[cfg(test)]
    pub(super) fn with_locked_slot_for_test<T>(&self, f: impl FnOnce() -> T) -> T {
        let _slot = self.slot.lock().unwrap();
        f()
    }

    #[cfg(test)]
    pub(super) fn expired_job_for_test(
        self: &Arc<Self>,
    ) -> (SourceJob, crate::worker::UiSender<Result<(), String>>) {
        let (signal, send) = WorkerJob::expired_for_test();
        self.wanted.store(true, Ordering::Release);
        let epoch = self.epoch.fetch_add(1, Ordering::AcqRel) + 1;
        (
            SourceJob::Resume {
                signal,
                receipt: self.clone(),
                epoch,
                ready_signal: AtomicBool::new(false),
                fresh: Arc::new(Mutex::new(None)),
                delivered: AtomicBool::new(false),
            },
            send,
        )
    }

    #[cfg(test)]
    pub(super) fn recover_probes_for_test(&self) -> usize {
        self.recover_probes.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(super) fn ready_for_test(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }

    pub(super) fn consumed(&self) -> bool {
        self.consumed.load(Ordering::Acquire)
    }

    pub(super) fn recover(&self) -> Option<SourceProvider> {
        #[cfg(test)]
        self.recover_probes.fetch_add(1, Ordering::Relaxed);
        if self.wanted.load(Ordering::Acquire) || !self.ready.load(Ordering::Acquire) {
            return None;
        }
        self.take()
    }

    fn take(&self) -> Option<SourceProvider> {
        if !self.ready.load(Ordering::Acquire) {
            return None;
        }
        let mut slot = self.slot.try_lock().ok()?;
        let view = slot.take()?;
        self.ready.store(false, Ordering::Release);
        Some(view)
    }
}

/// The guard exists before launch, including pool rejection. Even an unpolled
/// successful signal cannot dispose the only retained provider.
pub(super) struct SourceReturn {
    receipt: Arc<SourceReceipt>,
    view: Option<SourceProvider>,
}
impl Drop for SourceReturn {
    fn drop(&mut self) {
        if let Some(view) = self.view.take() {
            *self
                .receipt
                .slot
                .lock()
                .unwrap_or_else(|error| error.into_inner()) = Some(view);
            self.receipt.ready.store(true, Ordering::Release);
            self.receipt.notify();
        }
    }
}

/// A changed-file candidate retains the original receipt's publication proofs.
/// Rejection retires the uninstalled view through the shared disposal helper.
pub(super) struct FreshSource {
    pub runtime: Option<super::buffer_store::RuntimeId>,
    pub active: Option<super::buffer_store::RuntimeId>,
    pub resource: Arc<crate::resource::ResourceData>,
    pub view: super::entry_view::Retired<Box<SourceView>>,
}

/// An ordinary open or a readiness-only owned resume. Dropping the latter
/// releases the request, while Navigation continues to own its receipt.
pub(super) enum SourceJob {
    Open(WorkerJob<Opened>),
    Kill(Box<super::navigation::KillVisit>),
    Resume {
        signal: WorkerJob<()>,
        receipt: Arc<SourceReceipt>,
        epoch: u64,
        ready_signal: AtomicBool,
        fresh: Arc<Mutex<Option<super::entry_view::Retired<Box<SourceView>>>>>,
        delivered: AtomicBool,
    },
}
impl From<WorkerJob<Opened>> for SourceJob {
    fn from(job: WorkerJob<Opened>) -> Self {
        Self::Open(job)
    }
}
impl SourceJob {
    /// Borrow preparation facts from a completed retained return without
    /// consuming its recoverable provider. Dropping this job still returns it.
    pub(super) fn capture_return_windows(
        &self,
        count: usize,
        permit: &WorkerPermit,
    ) -> Result<Vec<super::navigation::WindowPreparation>, String> {
        let Self::Resume {
            signal,
            receipt,
            epoch,
            ready_signal,
            ..
        } = self
        else {
            return Err("Return is not a retained source".to_owned());
        };
        loop {
            permit.check()?;
            if receipt.epoch.load(Ordering::Acquire) != *epoch {
                return Err("Source return was superseded".to_owned());
            }
            if let Some(result) = resume_ready(signal, ready_signal) {
                result?;
                if receipt.ready.load(Ordering::Acquire) {
                    let mut slot = receipt
                        .slot
                        .lock()
                        .map_err(|_| "Source return slot poisoned")?;
                    if let Some(view) = slot.as_mut() {
                        return Ok((0..count)
                            .map(|_| view.payload_mut().capture_return_window())
                            .collect());
                    }
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    pub(super) fn poll(&self) -> Option<Result<Opened, String>> {
        match self {
            Self::Open(job) => job.poll(),
            Self::Kill(visit) => visit.poll(),
            Self::Resume {
                signal,
                receipt,
                ready_signal,
                fresh,
                delivered,
                ..
            } => {
                if delivered.load(Ordering::Acquire) {
                    return None;
                }
                if let Err(error) = resume_ready(signal, ready_signal)? {
                    delivered.store(true, Ordering::Release);
                    return Some(Err(error));
                }
                if let Some(view) = fresh.lock().unwrap().take() {
                    delivered.store(true, Ordering::Release);
                    return Some(Ok(Opened::FreshSource(Box::new(FreshSource {
                        runtime: receipt.runtime,
                        active: receipt.active,
                        resource: receipt.resource.clone(),
                        view,
                    }))));
                }
                let view = receipt.take()?;
                delivered.store(true, Ordering::Release);
                receipt.consumed.store(true, Ordering::Release);
                receipt.notify();
                Some(Ok(Opened::Source(view)))
            }
        }
    }

    #[cfg(test)]
    pub(super) fn wait_ready(&mut self) {
        match self {
            Self::Open(job) => job.wait_ready(),
            Self::Kill(visit) => visit.wait_ready(),
            Self::Resume { signal, .. } => signal.wait_ready(),
        }
    }

    #[cfg(test)]
    pub(super) fn wait_result(&self) -> Result<Opened, String> {
        loop {
            if let Some(result) = self.poll() {
                return result;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
}
fn resume_ready(signal: &WorkerJob<()>, ready: &AtomicBool) -> Option<Result<(), String>> {
    if !ready.load(Ordering::Acquire) {
        match signal.poll()? {
            Ok(()) => ready.store(true, Ordering::Release),
            Err(error) => return Some(Err(error)),
        }
    }
    Some(Ok(()))
}
impl Drop for SourceJob {
    fn drop(&mut self) {
        if let Self::Resume { receipt, epoch, .. } = self {
            if receipt.epoch.load(Ordering::Acquire) != *epoch {
                return;
            }
            receipt.wanted.store(false, Ordering::Release);
            receipt.notify();
        }
    }
}

pub(super) enum ResumeTarget {
    Keep,
    Mark(SourceMark),
    FileLink(FileLink),
    Resize(SourceMark, usize, usize),
}

/// Whether a captured resource still represents this path. A missing file can
/// use the exact loaded bytes; other metadata failures must take the normal
/// fallible disk path so they are reported to the caller.
pub(super) fn captured_resource_is_usable(
    link: &FileLink,
    resource: &crate::resource::ResourceData,
    permit: &WorkerPermit,
) -> bool {
    resource.retained_file_is_usable(&link.path, link.revision.as_deref(), true, permit)
}

/// A file opening off the UI thread for a followed link: a source view, a
/// document buffer or a link's resolved target, as [`Opened`] says.
pub(super) struct OpenJob {
    inner: SourceJob,
    target: String,
    /// What the echo area says once the open lands, such as why `M-.`
    /// went there.
    note: Option<String>,
}

/// A consumed open completion. Chained opens keep its optional landing note.
pub(super) struct OpenReady {
    pub result: Result<Opened, String>,
    pub note: Option<String>,
}

impl OpenJob {
    /// Run `work` on a worker named `label`, for the file or link shown as
    /// `target` in the statuses.
    pub(super) fn spawn(
        target: String,
        label: &'static str,
        work: impl FnOnce(&WorkerPermit) -> Result<Opened, String> + Send + 'static,
    ) -> Self {
        Self {
            inner: WorkerJob::spawn_waking(label, work).into(),
            target,
            note: None,
        }
    }

    pub(super) fn start(link: FileLink, width: usize, height: usize) -> Self {
        Self::spawn(
            display_home_path(&link.path),
            "Source preview",
            move |permit| {
                let envelope = super::load_resource_envelope(&link, None, width)
                    .map_err(|error| error.to_string())?;
                if envelope.mode.document().is_some() {
                    return Ok(Opened::resolved(link, envelope));
                }
                let mut view = SourceView::from_envelope(&link, envelope, width, height)
                    .map_err(|error| error.to_string())?;
                view.wait_for_first_viewport(permit)?;
                Ok(Opened::source(view))
            },
        )
    }

    /// Show a buried source view again, already moved to the link's target,
    /// once [`resume_buried_source`] has highlighted the rows on screen.
    pub(super) fn resume(target: String, inner: SourceJob) -> Self {
        Self {
            target,
            inner,
            note: None,
        }
    }

    /// This open, saying `note` in the echo area once it lands.
    pub(super) fn with_note(self, note: Option<String>) -> Self {
        Self { note, ..self }
    }

    /// The note to show once the open lands.
    pub(super) fn note(&self) -> Option<&str> {
        self.note.as_deref()
    }

    pub(super) fn opening_status(&self) -> String {
        format!("Opening {}…", self.target)
    }

    pub(super) fn cancelled_status(&self) -> String {
        format!("Cancelled opening {}", self.target)
    }

    pub(super) fn poll(&self) -> Option<Result<Opened, String>> {
        self.inner.poll().map(|result| {
            result.map_err(|error| format!("Could not open {}: {error}", self.target))
        })
    }
}

/// Prepare a source view at its final viewport before the UI may display it.
/// History and mark previews use the same boundary as file opens.
pub(super) fn prepared_source(
    link: FileLink,
    mode: &'static MajorMode,
    mark: SourceMark,
    width: usize,
    height: usize,
    picker_rows: Option<usize>,
    resource: Option<(
        Arc<crate::resource::ResourceData>,
        Option<std::time::SystemTime>,
    )>,
) -> WorkerJob<Opened> {
    WorkerJob::spawn_waking("Source preview", move |permit| {
        permit.check()?;
        let resource =
            resource.filter(|(data, _)| captured_resource_is_usable(&link, data, permit));
        let mut view = match resource {
            Some((resource, _)) => {
                SourceView::from_resource(&link, mode, width, height, None, resource)
            }
            None => SourceView::open_in_mode(&link, mode, width, height),
        }
        .map_err(|error| error.to_string())?;
        view.set_external_picker_rows(picker_rows);
        view.restore_external_mark(mark);
        view.wait_for_first_viewport(permit)?;
        Ok(Opened::source(view))
    })
}

/// Resume the receipt's one provider. A repeated visit waits for its previous
/// worker to relinquish the same lease, instead of opening another provider.
pub(super) fn resume_buried_source(receipt: Arc<SourceReceipt>, target: ResumeTarget) -> SourceJob {
    resume_source_with(receipt, target, |view, permit| {
        if view.resume_highlighting() {
            if let Err(error) = view.wait_for_first_viewport(permit) {
                if permit.cancelled() {
                    return Err(error);
                }
            }
        }
        Ok(())
    })
}

pub(super) fn resume_source_with(
    receipt: Arc<SourceReceipt>,
    target: ResumeTarget,
    prepare: impl FnOnce(&mut SourceView, &WorkerPermit) -> Result<(), String> + Send + 'static,
) -> SourceJob {
    let epoch = receipt.epoch.fetch_add(1, Ordering::AcqRel) + 1;
    receipt.wanted.store(true, Ordering::Release);
    // Construct the guard before passing the closure to the worker launcher.
    let mut returned = SourceReturn {
        view: receipt.take(),
        receipt: receipt.clone(),
    };
    if let Some(view) = &mut returned.view {
        view.prepare_worker_view();
    }
    let fresh = Arc::new(Mutex::new(None));
    let fresh_result = fresh.clone();
    let signal = WorkerJob::spawn_waking("Source preview", move |permit| {
        while returned.view.is_none() {
            permit.check()?;
            returned.view = returned.receipt.take();
            if returned.view.is_none() {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
        permit.check()?;
        let previous = returned.view.as_mut().unwrap();
        previous.prepare_worker_view();
        previous.restore_cancelled_resume(permit)?;
        let previous = returned.view.as_ref().unwrap();
        let (path, revision) = previous.mark_key();
        let link = FileLink {
            path,
            revision,
            line: None,
            search: None,
            column: None,
        };
        let mut replacement = if !captured_resource_is_usable(&link, &previous.resource, permit) {
            let (width, height, _, _) = previous.panel_geometry();
            let mark = previous.mark();
            let mut view =
                SourceView::open_in_mode(&link, previous.buffer.major_mode, width, height)
                    .map_err(|error| error.to_string())?;
            view.restore_external_mark(mark);
            Some(view)
        } else {
            None
        };
        let replacing = replacement.is_some();
        let view = match replacement.as_mut() {
            Some(view) => view,
            None => {
                let original = returned.view.as_mut().unwrap();
                original.capture_resume_origin(returned.receipt.active);
                original.payload_mut()
            }
        };
        view.prepare_worker_view();
        match target {
            ResumeTarget::Keep => {}
            ResumeTarget::Mark(mark) => view.restore_external_mark(mark),
            ResumeTarget::FileLink(link) => {
                let line = if link.line.is_some() || link.search.is_some() {
                    super::source_view::reload::ready_outline(view, permit)?;
                    view.link_line(&link)
                        .ok_or("Source outline unavailable")?
                        .map_err(|error| error.to_string())?
                } else {
                    view.mark().line
                };
                view.aim_at_link(line, link.search.as_deref(), link.column);
            }
            ResumeTarget::Resize(mark, width, height) => {
                view.resize(width, height);
                view.restore_external_mark(mark);
            }
        }
        prepare(view, permit)?;
        if replacing {
            view.wait_for_first_viewport(permit)?;
        }
        if let Some(view) = replacement {
            *fresh_result.lock().unwrap() = Some(super::entry_view::Retired::new(Box::new(view)));
        }
        drop(returned); // Publish the recoverable payload before readiness.
        Ok(())
    });
    SourceJob::Resume {
        signal,
        receipt,
        epoch,
        ready_signal: AtomicBool::new(false),
        fresh,
        delivered: AtomicBool::new(false),
    }
}

/// Open the startup source view, narrowed to the `zoom` target if given.
#[cfg(test)]
pub(super) fn prepare_initial_source(
    link: FileLink,
    zoom: Option<crate::navigation_target::JumpTarget>,
    source_location: Option<(usize, usize)>,
    width: usize,
    height: usize,
) -> WorkerJob<SourceView> {
    prepare_initial_source_with_input(link, None, zoom, source_location, width, height)
}

pub(super) fn prepare_initial_source_from_envelope(
    link: FileLink,
    envelope: crate::loading::Envelope,
    zoom: Option<crate::navigation_target::JumpTarget>,
    source_location: Option<(usize, usize)>,
    width: usize,
    height: usize,
) -> WorkerJob<SourceView> {
    prepare_initial_source_with_input(link, Some(envelope), zoom, source_location, width, height)
}

fn prepare_initial_source_with_input(
    link: FileLink,
    envelope: Option<crate::loading::Envelope>,
    zoom: Option<crate::navigation_target::JumpTarget>,
    source_location: Option<(usize, usize)>,
    width: usize,
    height: usize,
) -> WorkerJob<SourceView> {
    WorkerJob::spawn_waking("Source open", move |permit| {
        let mut view = match envelope {
            Some(envelope) => SourceView::from_envelope(&link, envelope, width, height),
            None => SourceView::open(&link, width, height),
        }
        .map_err(|error| error.to_string())?;
        if let Some(target) = &zoom {
            view.zoom_to_target(target, permit)?;
        }
        if let Some((line, column)) = source_location {
            let source = crate::navigation_target::ResolvedSource::at(
                &view.buffer.resource,
                line,
                column,
                permit,
            )?
            .ok_or_else(|| "source position is outside the loaded text".to_owned())?;
            let mark = super::initial_source_mark(&link.path, source);
            if !super::buffer::LandOnMark::land_on_mark(&mut view, &mark) {
                return Err("source position has no display row".to_owned());
            }
        }
        view.wait_for_first_viewport(permit)?;
        Ok(view)
    })
}

pub(super) fn prepare_existing_source(
    view: SourceView,
    mark: SourceMark,
    width: usize,
    height: usize,
    picker_rows: Option<usize>,
) -> WorkerJob<SourceView> {
    WorkerJob::spawn("Source preview", move |permit| {
        resized_source(view, mark, width, height, picker_rows, permit)
    })
}

/// [`prepare_existing_source`] for a pending visit, which hands back an
/// [`Opened`] like every other job of the navigation.
pub(super) fn prepare_resized_visit(
    mut view: super::buffer_store::Provider<Box<SourceView>>,
    mark: SourceMark,
    width: usize,
    height: usize,
) -> WorkerJob<Opened> {
    view.prepare_worker_view();
    WorkerJob::spawn_waking("Source preview", move |permit| {
        let (identity, payload) = view.split();
        resized_source(*payload, mark, width, height, None, permit).map(|view| {
            Opened::Source(super::buffer_store::Provider::join(
                identity,
                Box::new(view),
            ))
        })
    })
}

/// Resize through the native adapter while retaining the fresh result's guards.
pub(super) fn prepare_resized_fresh(
    mut prepared: FreshSource,
    mark: SourceMark,
    width: usize,
    height: usize,
) -> WorkerJob<Opened> {
    WorkerJob::spawn_waking("Source preview", move |permit| {
        let view = *prepared.view.into_inner();
        let view = resized_source(view, mark, width, height, None, permit)?;
        prepared.view = super::entry_view::Retired::new(Box::new(view));
        Ok(Opened::FreshSource(Box::new(prepared)))
    })
}

/// Keep all prepared reload windows in the same resize/readiness result.
pub(super) fn prepare_resized_reload(
    mut reload: super::navigation::reload::Reloaded,
    width: usize,
    height: usize,
) -> WorkerJob<Opened> {
    WorkerJob::spawn_waking("Reload source resize", move |permit| {
        let Opened::Source(view) = reload.primary else {
            return Err("Reload resize requires a source view".to_owned());
        };
        let mark = view.mark();
        let (identity, payload) = view.split();
        let view = resized_source(*payload, mark, width, height, None, permit)?;
        reload.primary = Opened::Source(super::buffer_store::Provider::join(
            identity,
            Box::new(view),
        ));
        Ok(Opened::Reload(Box::new(reload)))
    })
}

fn resized_source(
    mut view: SourceView,
    mark: SourceMark,
    width: usize,
    height: usize,
    picker_rows: Option<usize>,
    permit: &WorkerPermit,
) -> Result<SourceView, String> {
    view.resize(width, height);
    view.set_external_picker_rows(picker_rows);
    view.restore_external_mark(mark);
    view.wait_for_first_viewport(permit)?;
    Ok(view)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        path::PathBuf,
        sync::mpsc,
        thread,
        time::{Duration, Instant},
    };

    #[test]
    fn failed_open_returns_an_error_without_blocking_the_caller() {
        let link = FileLink {
            path: PathBuf::from("/nonexistent/ov-async-open-test.rs"),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let job = OpenJob::start(link, 80, 24);
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(result) = job.poll() {
                assert!(matches!(result, Err(error) if error.contains("ov-async-open-test.rs")));
                break;
            }
            assert!(Instant::now() < deadline, "open worker stopped responding");
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn automatic_source_open_detects_shebang_and_routes_document_cookie() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[
            ("script", b"#!/usr/bin/env python3\nprint(42)\n"),
            ("notes", b"# -*- org -*-\n* Heading\n"),
        ]);
        let link = |name: &str| FileLink {
            path: fixture.path().join(name),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let source = OpenJob::start(link("script"), 80, 24)
            .inner
            .wait_result()
            .unwrap()
            .into_source();
        assert!(source.first_viewport_has_syntax_color());
        assert!(matches!(
            OpenJob::start(link("notes"), 80, 24)
                .inner
                .wait_result()
                .unwrap(),
            Opened::Resolved(_)
        ));
    }

    #[test]
    fn opened_source_has_its_first_syntax_viewport_ready() {
        let path = std::env::temp_dir().join(format!("ov-syntax-open-{}.rs", std::process::id()));
        std::fs::write(&path, "fn highlighted() { let value = 1; }\n").unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: Some(1),
            search: None,
            column: None,
        };
        let job = OpenJob::start(link, 80, 24);
        let deadline = Instant::now() + Duration::from_secs(5);
        let view = loop {
            if let Some(result) = job.poll() {
                break result.unwrap().into_source();
            }
            assert!(
                Instant::now() < deadline,
                "initial syntax viewport was not ready"
            );
            thread::sleep(Duration::from_millis(1));
        };
        assert!(view.first_viewport_ready());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn prepared_mjs_mark_is_styled_at_its_restored_viewport() {
        let path = std::env::temp_dir().join(format!("ov-mark-preview-{}.mjs", std::process::id()));
        let mut content = String::new();
        for index in 0..300 {
            content.push_str(&format!(
                "export const item{index} = /sample/.test('sample');\n"
            ));
        }
        std::fs::write(&path, content).unwrap();
        let job = prepared_source(
            FileLink {
                path: path.clone(),
                revision: None,
                line: None,
                search: None,
                column: None,
            },
            crate::mode::mode_for(&path),
            SourceMark {
                exact: None,
                line: 250,
                column: 1,
                screen_offset: 4,
            },
            80,
            24,
            Some(6),
            None,
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        let view = loop {
            if let Some(result) = job.poll() {
                break result.unwrap().into_source();
            }
            assert!(Instant::now() < deadline, "mjs mark preview did not finish");
            thread::sleep(Duration::from_millis(1));
        };
        assert_eq!(view.mark().line, 250);
        assert!(view.first_viewport_ready());
        assert!(view.first_viewport_has_syntax_color());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn prepared_source_uses_exact_captured_bytes_after_deletion() {
        let path =
            std::env::temp_dir().join(format!("ov-deleted-source-{}.rs", std::process::id()));
        let text = "fn retained() {}\n";
        std::fs::write(&path, text).unwrap();
        let resource =
            crate::resource::ResourceData::from_file(text.as_bytes().to_vec(), None, &path);
        let modified = resource.modified;
        std::fs::remove_file(&path).unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        assert!(captured_resource_is_usable(
            &link,
            &resource,
            &WorkerPermit::for_test()
        ));
        let job = prepared_source(
            link,
            crate::mode::mode_for(&path),
            SourceMark {
                exact: None,
                line: 1,
                column: 1,
                screen_offset: 0,
            },
            80,
            24,
            None,
            Some((resource, modified)),
        );
        let view = job.wait_result().unwrap().into_source();
        assert!(view.buffer.resource.text().unwrap().contains("fn retained"));
    }

    #[test]
    fn captured_source_does_not_hide_other_metadata_errors() {
        let root =
            std::env::temp_dir().join(format!("ov-unreadable-source-{}", std::process::id()));
        let parent = root.join("parent");
        std::fs::create_dir_all(&parent).unwrap();
        let path = parent.join("code.rs");
        std::fs::write(&path, "fn retained() {}\n").unwrap();
        let resource =
            crate::resource::ResourceData::from_file(b"fn retained() {}\n".to_vec(), None, &path);
        std::fs::remove_dir_all(&parent).unwrap();
        std::fs::write(&parent, "not a directory").unwrap();
        let link = FileLink {
            path,
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        assert!(!captured_resource_is_usable(
            &link,
            &resource,
            &WorkerPermit::for_test()
        ));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn open_deadline_names_the_target() {
        let (inner, _send) = WorkerJob::expired_for_test();
        let job = OpenJob {
            inner: inner.into(),
            target: "src/example.rs".to_owned(),
            note: None,
        };
        assert_eq!(job.opening_status(), "Opening src/example.rs…");
        assert!(
            matches!(job.poll(), Some(Err(error)) if error.contains("src/example.rs") && error.contains("timed out"))
        );
    }

    #[test]
    fn queued_unpolled_borrowed_result_disposes_after_actual_send() {
        use crate::tui::buffer_store::{
            Availability, BufferStore, IdentityError, Provisional, ResourceKey,
        };
        struct DropProbe(mpsc::Sender<()>);
        impl Drop for DropProbe {
            fn drop(&mut self) {
                let _ = self.0.send(());
            }
        }
        let (signal, dropped) = mpsc::channel();
        let mut store = BufferStore::default();
        let registered = store
            .register(
                Provisional {
                    key: ResourceKey(PathBuf::from("queued.org"), None),
                    payload: DropProbe(signal),
                },
                &crate::mode::ORG_MODE,
            )
            .unwrap();
        let runtime = registered.lease.runtime();
        let borrowed = registered.begin_work().ok().unwrap();
        let job = WorkerJob::spawn("Queued lease disposal", move |_| Ok(borrowed));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !job.finished() {
            assert!(
                Instant::now() < deadline,
                "worker must finish its real send"
            );
            std::thread::yield_now();
        }
        assert_eq!(store.validate(runtime), Ok(Availability::CheckedOut));
        drop(job);
        dropped.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(store.validate(runtime), Err(IdentityError::InvalidBuffer));
    }
}
