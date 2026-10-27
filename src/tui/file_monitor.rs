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
#[derive(Default)]
pub(super) struct FileMonitor {
    #[cfg(test)]
    pub(super) reconciliations: usize,
    #[cfg(test)]
    pub(super) collections: usize,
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
fn disk_state(path: &std::path::Path) -> DiskState {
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
mod tests {
    use super::*;
    struct File {
        root: PathBuf,
        path: PathBuf,
    }
    impl File {
        fn new(name: &str) -> Self {
            let root =
                std::env::temp_dir().join(format!("ov-file-monitor-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&root).unwrap();
            let path = root.join("file.org");
            std::fs::write(&path, "* Initial\n").unwrap();
            Self { root, path }
        }
        fn resource(&self) -> Arc<ResourceData> {
            ResourceData::from_file(std::fs::read(&self.path).unwrap(), None, &self.path)
        }
    }
    impl Drop for File {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }
    fn quiet(resource: Arc<ResourceData>) -> (FileMonitor, crate::worker::UiSender<Observation>) {
        let (send, receive) = crate::worker::ui_channel(crate::wake::FILE_RESULTS);
        (
            FileMonitor {
                resources: vec![resource],
                subscription: 7,
                receive: Some(receive),
                ..Default::default()
            },
            send,
        )
    }
    fn sample(
        monitor: &mut FileMonitor,
        send: &crate::worker::UiSender<Observation>,
        paths: &[PathBuf],
    ) -> Update {
        // Exercise the same sampling loop as the worker without timer sleeps.
        let mut observed = monitor.observed.clone();
        scan(
            paths,
            &mut observed,
            &WorkerPermit::for_test(),
            |path, state| {
                send.send(Observation {
                    subscription: monitor.subscription,
                    kind: ObservationKind::Changed(path.clone(), state.clone()),
                })
                .unwrap();
                true
            },
        )
        .unwrap();
        monitor.poll()
    }
    #[test]
    fn unchanged_loaded_snapshots_need_no_initial_file_publication() {
        let file = File::new("loaded-baseline");
        let resources = [file.resource(), file.resource()];
        let mut observed = loaded_baselines(&resources);
        assert_eq!(observed.len(), 1);
        let mut publications = 0;
        scan(
            std::slice::from_ref(&file.path),
            &mut observed,
            &WorkerPermit::for_test(),
            |_, _| {
                publications += 1;
                true
            },
        )
        .unwrap();
        assert_eq!(publications, 0);
        assert!(resources.iter().all(|resource| !resource.stale()));
    }

    #[test]
    fn initial_probe_detects_changes_missing_and_unreadable_after_loading() {
        let file = File::new("initial-probe");
        let resources = [file.resource()];
        let baseline = loaded_baselines(&resources);
        std::fs::write(&file.path, "* Changed between loading and subscribing\n").unwrap();
        let mut changes = Vec::new();
        let mut observe = |observed: &mut HashMap<PathBuf, DiskState>| {
            scan(
                std::slice::from_ref(&file.path),
                observed,
                &WorkerPermit::for_test(),
                |_, state| {
                    changes.push(state.clone());
                    true
                },
            )
            .unwrap();
        };
        observe(&mut baseline.clone());
        std::fs::remove_file(&file.path).unwrap();
        observe(&mut baseline.clone());
        std::fs::create_dir(&file.path).unwrap();
        observe(&mut baseline.clone());
        assert!(matches!(
            changes.as_slice(),
            [
                DiskState::Present(_),
                DiskState::Missing,
                DiskState::Unreadable(std::io::ErrorKind::InvalidInput)
            ]
        ));
    }

    #[test]
    fn conflicting_or_unknown_loaded_stamps_require_initial_publication() {
        let file = File::new("conflicting-baseline");
        let old = file.resource();
        std::fs::write(&file.path, "* New generation\n").unwrap();
        let fresh = file.resource();
        for resources in [[old.clone(), fresh.clone()], [fresh.clone(), old.clone()]] {
            assert!(loaded_baselines(&resources).is_empty());
        }
        let (mut monitor, send) = quiet(old.clone());
        monitor.resources.push(fresh.clone());
        let update = sample(&mut monitor, &send, std::slice::from_ref(&file.path));
        assert!(update.notify && update.redraw && old.stale());
        assert!(!fresh.stale());
        let mut unknown = file.resource();
        Arc::get_mut(&mut unknown).unwrap().file_stamp = None;
        assert!(loaded_baselines(&[fresh, unknown]).is_empty());
    }

    #[test]
    fn visible_changes_notify_once_and_stay_stale_until_reload() {
        let file = File::new("transitions");
        let resource = file.resource();
        let (mut monitor, send) = quiet(resource.clone());
        let paths = [file.path.clone()];
        assert!(!sample(&mut monitor, &send, &paths).notify);
        assert!(!resource.stale());
        std::fs::write(&file.path, "* Changed content\n").unwrap();
        let changed = sample(&mut monitor, &send, &paths);
        assert!(changed.notify && changed.redraw && resource.stale());
        let repeated = sample(&mut monitor, &send, &paths);
        assert!(!repeated.notify && !repeated.redraw);
        std::fs::remove_file(&file.path).unwrap();
        assert!(sample(&mut monitor, &send, &paths).notify);
        assert!(!sample(&mut monitor, &send, &paths).notify);
        std::fs::write(&file.path, "* Initial\n").unwrap();
        assert!(sample(&mut monitor, &send, &paths).notify);
        assert!(resource.stale());
        let fresh = file.resource();
        assert!(!fresh.stale());
        assert!(!fresh.observe_disk(&disk_state(&file.path)));
        std::fs::write(&file.path, "* Changed after loading\n").unwrap();
        assert!(fresh.observe_disk(&disk_state(&file.path)));
        assert!(fresh.stale());
    }
    #[test]
    fn atomic_replacement_is_a_new_generation_even_with_same_mtime_and_size() {
        let file = File::new("rename");
        let resource = file.resource();
        let modified = std::fs::metadata(&file.path).unwrap().modified().unwrap();
        let replacement = file.root.join("replacement");
        std::fs::write(&replacement, "* Updated\n").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&replacement)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        std::fs::rename(&replacement, &file.path).unwrap();
        assert!(resource.observe_disk(&disk_state(&file.path)));
        assert!(resource.stale());
    }
    #[test]
    fn obsolete_subscription_cannot_mark_a_reloaded_resource() {
        let file = File::new("late-event");
        let resource = file.resource();
        let (mut monitor, send) = quiet(resource.clone());
        send.send(Observation {
            subscription: 6,
            kind: ObservationKind::Changed(file.path.clone(), DiskState::Missing),
        })
        .unwrap();
        let update = monitor.poll();
        assert!(!update.redraw && !update.notify && !resource.stale());
        // Visibility replacement cancels the old subscription and closes its
        // delivery channel; an old event cannot reach the replacement.
        monitor.reconcile(std::iter::empty());
        assert!(monitor.job.is_none());
        assert!(send
            .send(Observation {
                subscription: 7,
                kind: ObservationKind::Changed(file.path.clone(), DiskState::Missing)
            })
            .is_err());
    }
    #[test]
    fn renewal_preserves_observations_and_warm_polling_allocates_nothing() {
        let file = File::new("renewal");
        let resource = file.resource();
        let parked = file.resource();
        let (mut monitor, send) = quiet(resource.clone());
        monitor.resources.push(parked.clone());
        let paths = [file.path.clone()];
        sample(&mut monitor, &send, &paths);
        let observed = monitor.observed.clone();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                monitor.reconcile(
                    std::iter::once(resource.clone()).chain(std::iter::once(parked.clone())),
                );
                let update = monitor.poll();
                assert!(!update.notify && !update.redraw);
            }
        });
        assert_eq!(allocations, 0);
        // Inject completion directly: no wall-clock wait for the job lifetime.
        send.send(Observation {
            subscription: 7,
            kind: ObservationKind::Finished(true),
        })
        .unwrap();
        let update = monitor.poll();
        assert!(!update.notify && !update.redraw);
        assert_eq!(monitor.observed, observed);
        assert_eq!(monitor.subscription, 7);
        assert!(monitor.job.is_some());
        monitor.reconcile(std::iter::empty());
        assert!(monitor.job.is_none());
    }

    #[test]
    fn focus_only_resource_reorder_keeps_subscription_without_allocating() {
        let selected = File::new("focus-reorder-selected");
        let parked = File::new("focus-reorder-parked");
        let selected_resource = selected.resource();
        let parked_resource = parked.resource();
        let (mut monitor, _send) = quiet(selected_resource.clone());
        monitor.resources.push(parked_resource.clone());
        monitor.observed = loaded_baselines(&monitor.resources);
        let subscription = monitor.subscription;

        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            monitor.reconcile(
                std::iter::once(parked_resource.clone())
                    .chain(std::iter::once(selected_resource.clone())),
            );
        });

        assert_eq!(allocations, 0);
        assert_eq!(monitor.subscription, subscription);
        assert!(monitor.job.is_none(), "focus reorder restarted the monitor");
        assert!(
            monitor.receive.is_some(),
            "focus reorder replaced its receiver"
        );
        assert!(monitor
            .resources
            .iter()
            .any(|resource| Arc::ptr_eq(resource, &selected_resource)));
        assert!(monitor
            .resources
            .iter()
            .any(|resource| Arc::ptr_eq(resource, &parked_resource)));
    }

    #[test]
    fn one_path_change_updates_every_visible_resource_for_that_path() {
        let file = File::new("shared-visible-path");
        let selected = file.resource();
        let parked = file.resource();
        let (mut monitor, send) = quiet(selected.clone());
        monitor.resources.push(parked.clone());
        assert_eq!(
            watch_paths(&monitor.resources).as_slice(),
            std::slice::from_ref(&file.path)
        );

        std::fs::write(&file.path, "* Changed in both windows\n").unwrap();
        let update = sample(&mut monitor, &send, std::slice::from_ref(&file.path));

        assert!(update.notify && update.redraw);
        assert!(selected.stale());
        assert!(parked.stale());
        let repeated = sample(&mut monitor, &send, std::slice::from_ref(&file.path));
        assert!(!repeated.notify && !repeated.redraw);
    }
    #[test]
    fn disconnected_monitor_stops_after_one_retry() {
        let file = File::new("failure");
        let resource = file.resource();
        let (mut monitor, send) = quiet(resource);
        monitor.failures = 1;
        drop(send);
        assert!(monitor.poll().stopped);
        assert!(monitor.job.is_none());
        assert!(!monitor.poll().stopped);
    }
    #[test]
    fn shared_file_is_watched_once_and_preview_owns_visible_freshness() {
        use crate::document::OutlineDocument;
        use crate::tui::{
            navigation::{Buffer, DocumentBuffer, IntoOwnedBuffer, Navigation, PreviewedBuffer},
            App,
        };
        let file = File::new("preview");
        let origin_resource = file.resource();
        assert_eq!(
            watch_paths(&[origin_resource.clone(), file.resource()]).as_slice(),
            std::slice::from_ref(&file.path)
        );
        let origin = OutlineDocument::from_resource(
            &crate::mode::ORG_MODE,
            origin_resource.clone(),
            &file.path,
        )
        .unwrap();
        let mut nav = Navigation::new(
            App::from_document(&origin, &file.path, 54, 30),
            None,
            false,
            file.path.clone(),
        );
        let selected = nav.selected_id;
        let preview_path = file.root.join("preview.org");
        std::fs::write(&preview_path, "* Preview\nneedle body\n").unwrap();
        let preview_resource =
            ResourceData::from_file(std::fs::read(&preview_path).unwrap(), None, &preview_path);
        let preview = OutlineDocument::from_resource(
            &crate::mode::ORG_MODE,
            preview_resource.clone(),
            &preview_path,
        )
        .unwrap();
        let app = App::from_document(&preview, &preview_path, 54, 30);
        let key = (preview_path.clone(), None);
        let provider = nav.admit_provider(
            Buffer::Document(Box::new(DocumentBuffer::new(app, preview))).into_owned(&key),
        );
        let (_rest, parts) = PreviewedBuffer::split(key, provider);
        let _origin = nav.replace_display(parts);
        assert_eq!(nav.selected_id, selected);
        let visible = nav.visible_file_resource().unwrap();
        assert!(Arc::ptr_eq(&visible, &preview_resource));
        assert!(!Arc::ptr_eq(&visible, &origin_resource));
        nav.app.start_search(1);
        nav.app.search_mut().unwrap().query = "needle".to_owned();
        let point = nav.app.current_mark();
        let (mut monitor, send) = quiet(visible);
        std::fs::write(&preview_path, "* Changed preview\n").unwrap();
        assert!(sample(&mut monitor, &send, &[preview_path]).notify);
        assert!(preview_resource.stale());
        assert!(!origin_resource.stale());
        assert_eq!(nav.app.search().unwrap().query, "needle");
        assert_eq!(nav.app.current_mark(), point);
        assert!(
            ov_text::strip_ansi(&crate::tui::modeline::modeline(&nav.app, 54)).contains("(stale)")
        );
    }
}
