//! One cancellable subscription to the file resources actually on screen.
//! The worker observes disk; UI publication owns freshness and notifications.
use super::async_open::{WorkerJob, WorkerPermit};
use crate::resource::{DiskState, FileStamp, ResourceData};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{mpsc, Arc},
    thread,
    time::{Duration, Instant},
};

const INTERVAL: Duration = Duration::from_millis(500);
const LIFETIME: Duration = Duration::from_secs(15);

struct Observation {
    subscription: u64,
    kind: ObservationKind,
}
enum ObservationKind {
    Changed(PathBuf, DiskState),
    Finished(bool),
}
pub(super) struct Opening {
    pub window: super::window::WindowRef,
    pub runtime: super::buffer_store::RuntimeId,
    pub resource: Arc<ResourceData>,
}

pub(super) struct OpeningReload(pub Opening);

#[derive(Default)]
pub(super) struct FileMonitor {
    #[cfg(test)]
    pub(super) reconciliations: usize,
    #[cfg(test)]
    pub(super) collections: usize,
    opening: Option<WorkerJob<Option<OpeningReload>>>,
    reload: Option<OpeningReload>,
    resources: Vec<Arc<ResourceData>>,
    subscription: u64,
    observed: HashMap<PathBuf, DiskState>,
    job: Option<WorkerJob<()>>,
    receive: Option<crate::worker::UiReceiver<Observation>>,
    failures: u8,
}
#[derive(Default)]
pub(super) struct Update {
    pub redraw: bool,
    pub notify: bool,
    pub stopped: bool,
}
impl FileMonitor {
    pub(super) fn check_opening(&mut self, opening: Opening) {
        self.reload = None;
        let Some(path) = opening.resource.backing_path.clone() else {
            return;
        };
        if opening.resource.revision.is_some() {
            return;
        }
        self.opening = Some(WorkerJob::spawn_waking_with(
            "Opening file check",
            || super::wake::result_ready_for(crate::wake::FILE_RESULTS),
            move |permit| {
                let changed = !opening
                    .resource
                    .retained_file_is_usable(&path, None, false, permit);
                permit.check()?;
                Ok(changed.then_some(OpeningReload(opening)))
            },
        ));
    }

    #[cfg(test)]
    pub(super) fn opening_pending(&self) -> bool {
        self.opening.is_some()
    }

    pub(super) fn take_reload(&mut self) -> Option<OpeningReload> {
        self.reload.take()
    }

    /// Caller supplies displayed resources, not buried picker origins.
    pub(super) fn reconcile<I>(&mut self, resources: I)
    where
        I: Iterator<Item = Arc<ResourceData>> + Clone,
    {
        #[cfg(test)]
        {
            self.reconciliations += 1;
        }
        if same_resource_set(&self.resources, resources.clone()) {
            return;
        }
        self.job = None;
        self.receive = None;
        self.subscription = self
            .subscription
            .checked_add(1)
            .expect("file subscription exhausted");
        self.resources.clear();
        self.resources.extend(resources);
        self.observed = loaded_baselines(&self.resources);
        self.failures = 0;
        self.start();
    }
    fn start(&mut self) {
        let paths = watch_paths(&self.resources);
        if paths.is_empty() {
            return;
        }
        let subscription = self.subscription;
        let mut observed = self.observed.clone();
        let (send, receive) = crate::worker::ui_channel(crate::wake::FILE_RESULTS);
        self.receive = Some(receive);
        let failed_send = send.clone();
        self.job = Some(WorkerJob::spawn_observer(
            "Visible file monitor",
            LIFETIME + Duration::from_secs(5),
            move |permit| {
                // Disk observations are new causes, not descendants of opening
                // the subscription; suppression still belongs to its owner.
                let _independent = crate::event_trace::without_context();
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    watch(&paths, &mut observed, permit, |path, state| {
                        let delivered = send
                            .publish(Observation {
                                subscription,
                                kind: ObservationKind::Changed(path.clone(), state.clone()),
                            })
                            .is_ok();
                        if delivered {
                            file_changed(path);
                        }
                        delivered
                    })
                }))
                .unwrap_or_else(|_| Err("Visible file monitor panicked".to_owned()));
                // The explicit channel message precedes the wake. WorkerJob sends
                // its own completion only after this closure returns.
                if send
                    .publish(Observation {
                        subscription,
                        kind: ObservationKind::Finished(result.is_ok()),
                    })
                    .is_ok()
                {
                    if result.is_ok() {
                        // Renewing an unchanged subscription is maintenance,
                        // not another file interaction. The UI still polls it.
                        super::wake::result_ready_for(crate::wake::FILE_RESULTS);
                    } else {
                        super::wake::request_origin(crate::event_trace::Origin::File);
                    }
                }
                result
            },
        ));
        if self
            .job
            .as_ref()
            .and_then(WorkerJob::poll)
            .is_some_and(|result| result.is_err())
        {
            // A failed thread spawn has no worker to publish completion.
            let _ = failed_send.publish(Observation {
                subscription,
                kind: ObservationKind::Finished(false),
            });
            super::wake::request_origin(crate::event_trace::Origin::File);
        }
    }
    pub(super) fn poll(&mut self) -> Update {
        #[cfg(test)]
        {
            self.collections += 1;
        }
        let mut update = Update::default();
        if let Some(result) = self.opening.as_ref().and_then(WorkerJob::poll) {
            self.opening = None;
            if let Ok(reload) = result {
                self.reload = reload;
            }
        }
        let mut finished = None;
        let mut disconnected = false;
        if let Some(receive) = &self.receive {
            loop {
                let event = match receive.try_recv() {
                    Ok(event) => {
                        crate::event_trace::record_work(
                            crate::event_trace::WorkKind::Collected,
                            crate::wake::FILE_RESULTS,
                        );
                        event
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                };
                if event.subscription != self.subscription {
                    continue;
                }
                match event.kind {
                    ObservationKind::Changed(path, state) => {
                        self.observed.insert(path.clone(), state.clone());
                        for resource in &self.resources {
                            if resource.backing_path.as_ref() == Some(&path) {
                                let stale = resource.stale();
                                update.notify |= resource.observe_disk(&state);
                                update.redraw |= stale != resource.stale();
                            }
                        }
                    }
                    ObservationKind::Finished(success) => finished = Some(success),
                }
            }
        }
        if finished.is_none() {
            if let Some(result) = self.job.as_ref().and_then(WorkerJob::poll) {
                crate::event_trace::record_work(
                    crate::event_trace::WorkKind::Collected,
                    crate::wake::FILE_RESULTS,
                );
                finished = Some(result.is_ok());
            } else if disconnected {
                finished = Some(false);
            }
        }
        if let Some(success) = finished {
            self.job = None;
            self.receive = None;
            if success {
                self.failures = 0;
            } else {
                self.failures += 1;
            }
            if self.failures <= 1 {
                self.start();
            } else {
                update.stopped = true;
            }
        }
        update
    }
}

/// Resource identity is the subscription key, independent of selected-window
/// order. The visible frame set is small and bounded, so membership scans avoid
/// allocating a temporary set on every reconciliation.
fn same_resource_set<I>(current: &[Arc<ResourceData>], mut incoming: I) -> bool
where
    I: Iterator<Item = Arc<ResourceData>> + Clone,
{
    let mut ordered = incoming.clone();
    if current
        .iter()
        .all(|old| ordered.next().is_some_and(|new| Arc::ptr_eq(old, &new)))
        && ordered.next().is_none()
    {
        return true;
    }

    current
        .iter()
        .all(|old| incoming.clone().any(|new| Arc::ptr_eq(old, &new)))
        && incoming.all(|new| current.iter().any(|old| Arc::ptr_eq(old, &new)))
}

/// The observation payload is already queued before its cause is announced.
/// Resource identity uses the shared bounded snapshot format, without formatting.
fn file_changed(path: &std::path::Path) {
    if let Some(id) = super::wake::record_origin(crate::event_trace::Origin::File) {
        crate::event_trace::emit(super::interaction_context::resource_record(
            id,
            crate::event_trace::ResourceRole::Destination,
            path,
        ));
        crate::event_trace::flush();
    }
    super::wake::result_ready_for(crate::wake::FILE_RESULTS);
}

fn watch_paths(resources: &[Arc<ResourceData>]) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for resource in resources {
        if resource.revision.is_none() {
            if let Some(path) = &resource.backing_path {
                if !paths.contains(path) {
                    paths.push(path.clone());
                }
            }
        }
    }
    paths
}

/// Loaded stamps suppress only a proven unchanged first observation. The worker
/// still probes disk immediately, including changes since the loading boundary.
/// Disagreeing or unknown snapshots require publication to every visible owner.
fn loaded_baselines(resources: &[Arc<ResourceData>]) -> HashMap<PathBuf, DiskState> {
    let mut observed = HashMap::new();
    for path in watch_paths(resources) {
        let mut snapshots = resources.iter().filter(|resource| {
            resource.revision.is_none() && resource.backing_path.as_ref() == Some(&path)
        });
        let Some(stamp) = snapshots
            .next()
            .and_then(|resource| resource.file_stamp.as_ref())
        else {
            continue;
        };
        if snapshots.all(|resource| resource.file_stamp.as_ref() == Some(stamp)) {
            observed.insert(path, DiskState::Present(stamp.clone()));
        }
    }
    observed
}
/// What disk holds at `path` now. Blocking: call only on a worker. The file
/// monitor and the buffer list's unloaded-file check share it.
pub(super) fn disk_state(path: &std::path::Path) -> DiskState {
    match std::fs::metadata(path) {
        Ok(metadata) if metadata.is_file() => {
            DiskState::Present(FileStamp::from_metadata(&metadata))
        }
        Ok(_) => DiskState::Unreadable(std::io::ErrorKind::InvalidInput),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => DiskState::Missing,
        Err(error) => DiskState::Unreadable(error.kind()),
    }
}
fn watch(
    paths: &[PathBuf],
    observed: &mut HashMap<PathBuf, DiskState>,
    permit: &WorkerPermit,
    mut publish: impl FnMut(&PathBuf, &DiskState) -> bool,
) -> Result<(), String> {
    let until = Instant::now() + LIFETIME;
    while Instant::now() < until {
        permit.check()?;
        scan(paths, observed, permit, &mut publish)?;
        // No UI wake or frame is needed for an unchanged polling cycle.
        thread::sleep(INTERVAL);
    }
    Ok(())
}

fn scan(
    paths: &[PathBuf],
    observed: &mut HashMap<PathBuf, DiskState>,
    permit: &WorkerPermit,
    mut publish: impl FnMut(&PathBuf, &DiskState) -> bool,
) -> Result<(), String> {
    for path in paths {
        permit.check()?;
        let state = disk_state(path);
        if observed.get(path) != Some(&state) {
            if !publish(path, &state) {
                return Err("monitor subscriber closed".to_owned());
            }
            observed.insert(path.clone(), state);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
