use super::*;
struct File {
    root: PathBuf,
    path: PathBuf,
}
impl File {
    fn new(name: &str) -> Self {
        let root =
            std::env::temp_dir().join(format!("pere-file-monitor-{name}-{}", std::process::id()));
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
    std::assert_matches!(
        changes.as_slice(),
        [
            DiskState::Present(_),
            DiskState::Missing,
            DiskState::Unreadable(std::io::ErrorKind::InvalidInput)
        ]
    );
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
    assert!(
        send.send(Observation {
            subscription: 7,
            kind: ObservationKind::Changed(file.path.clone(), DiskState::Missing)
        })
        .is_err()
    );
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
    assert!(
        monitor
            .resources
            .iter()
            .any(|resource| Arc::ptr_eq(resource, &selected_resource))
    );
    assert!(
        monitor
            .resources
            .iter()
            .any(|resource| Arc::ptr_eq(resource, &parked_resource))
    );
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
        App,
        navigation::{Buffer, DocumentBuffer, IntoOwnedBuffer, Navigation, PreviewedBuffer},
    };
    let file = File::new("preview");
    let origin_resource = file.resource();
    assert_eq!(
        watch_paths(&[origin_resource.clone(), file.resource()]).as_slice(),
        std::slice::from_ref(&file.path)
    );
    let origin = OutlineDocument::from_resource(
        &crate::document::mode::ORG_MODE,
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
        &crate::document::mode::ORG_MODE,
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
        pere_text::strip_ansi(&crate::tui::modeline::modeline(&nav.app, 54)).contains("(stale)")
    );
}
