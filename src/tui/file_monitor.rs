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
    resources: Vec<Arc<ResourceData>>,
    subscription: u64,
    observed: HashMap<PathBuf, DiskState>,
    job: Option<WorkerJob<()>>,
    receive: Option<mpsc::Receiver<Observation>>,
    failures: u8,
}
#[derive(Default)]
pub(super) struct Update {
    pub redraw: bool,
    pub notify: bool,
    pub stopped: bool,
}
impl FileMonitor {
    /// Caller supplies distinct visible resources, not buried picker origins.
    pub(super) fn reconcile(&mut self, resources: &[Arc<ResourceData>]) {
        if self.resources.len() == resources.len()
            && self
                .resources
                .iter()
                .zip(resources)
                .all(|(old, new)| Arc::ptr_eq(old, new))
        {
            return;
        }
        self.job = None;
        self.receive = None;
        self.subscription = self
            .subscription
            .checked_add(1)
            .expect("file subscription exhausted");
        self.resources.clear();
        self.resources.extend_from_slice(resources);
        self.observed.clear();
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
        let (send, receive) = mpsc::channel();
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
                            .send(Observation {
                                subscription,
                                kind: ObservationKind::Changed(path.clone(), state.clone()),
                            })
                            .is_ok();
                        if delivered {
                            super::wake::request_origin(crate::event_trace::Origin::File);
                        }
                        delivered
                    })
                }))
                .unwrap_or_else(|_| Err("Visible file monitor panicked".to_owned()));
                // The explicit channel message precedes the wake. WorkerJob sends
                // its own completion only after this closure returns.
                if send
                    .send(Observation {
                        subscription,
                        kind: ObservationKind::Finished(result.is_ok()),
                    })
                    .is_ok()
                {
                    super::wake::request_origin(crate::event_trace::Origin::File);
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
            let _ = failed_send.send(Observation {
                subscription,
                kind: ObservationKind::Finished(false),
            });
            super::wake::request_origin(crate::event_trace::Origin::File);
        }
    }
    pub(super) fn poll(&mut self) -> Update {
        let mut update = Update::default();
        let mut finished = None;
        let mut disconnected = false;
        if let Some(receive) = &self.receive {
            loop {
                let event = match receive.try_recv() {
                    Ok(event) => event,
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
    fn quiet(resource: Arc<ResourceData>) -> (FileMonitor, mpsc::Sender<Observation>) {
        let (send, receive) = mpsc::channel();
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
        send: &mpsc::Sender<Observation>,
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
        monitor.reconcile(&[]);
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
        let (mut monitor, send) = quiet(resource.clone());
        let paths = [file.path.clone()];
        sample(&mut monitor, &send, &paths);
        let observed = monitor.observed.clone();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                monitor.reconcile(std::slice::from_ref(&resource));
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
        monitor.reconcile(&[]);
        assert!(monitor.job.is_none());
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
