use super::*;
use crate::resource::SnapshotAuthority;
use std::sync::{Weak, atomic::AtomicUsize};
struct Authority {
    own: Weak<Self>,
    generation: AtomicU64,
    reads: AtomicUsize,
    fail: AtomicBool,
    block_first: AtomicBool,
    cancelled_first: AtomicBool,
    path: PathBuf,
    fresh: &'static str,
}
impl SnapshotAuthority for Authority {
    fn path(&self) -> &Path {
        &self.path
    }
    fn matches(&self, path: &Path, pin: Option<&str>) -> bool {
        path == self.path && pin.is_none()
    }
    fn current(&self) -> Option<bool> {
        Some(self.generation.load(Ordering::Acquire) == 0)
    }
    fn change(&self) -> Option<u64> {
        Some(self.generation.load(Ordering::Acquire))
    }
    fn read(&self, permit: &WorkerPermit, _: bool) -> std::io::Result<Arc<ResourceData>> {
        permit.check().map_err(std::io::Error::other)?;
        let read = self.reads.fetch_add(1, Ordering::AcqRel);
        while read == 0 && self.block_first.load(Ordering::Acquire) {
            if let Err(error) = permit.check() {
                self.cancelled_first.store(true, Ordering::Release);
                return Err(std::io::Error::other(error));
            }
            std::thread::yield_now();
        }
        if self.fail.load(Ordering::Acquire) {
            return Err(std::io::Error::other("read failed"));
        }
        let mut resource =
            ResourceData::from_backend(self.fresh.as_bytes().to_vec(), None, "v2".into());
        Arc::get_mut(&mut resource).unwrap().authority = Some(self.own.upgrade().unwrap());
        Ok(resource)
    }
}
fn fixture() -> (Runtime, Arc<Authority>) {
    fixture_with_mode(&pere_syntax::prog::TEXT_MODE, "Fresh immutable host\n")
}
fn fixture_with_mode(mode: &'static MajorMode, fresh: &'static str) -> (Runtime, Arc<Authority>) {
    let authority = Arc::new_cyclic(|own| Authority {
        own: own.clone(),
        generation: AtomicU64::new(0),
        reads: AtomicUsize::new(0),
        fail: AtomicBool::new(false),
        block_first: AtomicBool::new(false),
        cancelled_first: AtomicBool::new(false),
        path: PathBuf::from("backend.txt"),
        fresh,
    });
    let runtime = mode.create_runtime(&authority.path, &crate::test_fixtures::catalog());
    let mut resource = ResourceData::from_backend(b"Old host\n".to_vec(), None, "v1".into());
    Arc::get_mut(&mut resource).unwrap().authority = Some(authority.clone());
    runtime.initialize(&resource);
    (runtime, authority)
}
fn delivered(runtime: &Runtime) -> Update {
    let limit = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        assert!(
            std::time::Instant::now() < limit,
            "backend delivery stalled: active={}, mode request={}",
            runtime.0.active.load(Ordering::Acquire),
            runtime.0.context.latest_sequence()
        );
        if let Some(update) = runtime.poll() {
            return update;
        }
        std::thread::yield_now();
    }
}
#[test]
fn originless_markdown_host_updates_keep_authority_and_reject_stale_preparation() {
    let mode = &crate::document::mode::MARKDOWN_MODE;
    let (runtime, authority) = fixture_with_mode(mode, "# Fresh host\nBody `literal`\n");
    authority.generation.store(1, Ordering::Release);
    let update = delivered(&runtime);
    let content = update.content.as_ref().unwrap();
    assert!(content.resource.origin.is_none());
    assert!(content.projection.origins.is_none());
    assert_ne!(content.projection.text, content.resource.text().unwrap());
    let replacement = update.replacement_runtime().unwrap();
    assert!(!replacement.same(&runtime));
    let document = update
        .prepare(mode, &authority.path, &WorkerPermit::for_test())
        .unwrap();
    assert!(document.contains("* Fresh host"));
    assert!(Arc::ptr_eq(document.resource(), &content.resource));
    assert_eq!(document.resource().version.as_deref(), Some("v2"));
    assert!(Arc::ptr_eq(
        document.resource().authority.as_ref().unwrap(),
        content.resource.authority.as_ref().unwrap()
    ));
    assert!(document.origins().resolve(0).is_none());
    authority.generation.store(2, Ordering::Release);
    assert!(!update.applicable(&runtime));
    assert!(
        update
            .prepare(mode, &authority.path, &WorkerPermit::for_test())
            .is_err()
    );
}

#[test]
fn backend_delivery_retains_one_host_and_reports_failure_once_per_change() {
    let (runtime, authority) = fixture();
    let (_, idle) = crate::alloc_count::count_allocations(|| {
        for _ in 0..1024 {
            assert!(runtime.poll().is_none());
            assert!(runtime.due().is_none());
        }
    });
    assert_eq!(idle, 0);
    authority.generation.store(1, Ordering::Release);
    let update = delivered(&runtime);
    assert!(update.replaces_host());
    assert!(!update.replacement_runtime().unwrap().same(&runtime));
    let content = update.content.as_ref().unwrap();
    assert_eq!(content.resource.version.as_deref(), Some("v2"));
    let (_, retry) = crate::alloc_count::count_allocations(|| {
        for _ in 0..1024 {
            let again = runtime.poll().unwrap();
            assert!(Arc::ptr_eq(again.content.as_ref().unwrap(), content));
            assert!(again.current());
        }
    });
    assert_eq!(retry, 0);
    assert_eq!(authority.reads.load(Ordering::Acquire), 1);
    update.acknowledge();
    authority.fail.store(true, Ordering::Release);
    authority.generation.store(2, Ordering::Release);
    let failed = delivered(&runtime);
    assert!(failed.content.is_err());
    failed.acknowledge();
    for _ in 0..1024 {
        assert!(runtime.poll().is_none());
    }
    assert_eq!(authority.reads.load(Ordering::Acquire), 2);
    authority.fail.store(false, Ordering::Release);
    authority.generation.store(3, Ordering::Release);
    assert!(delivered(&runtime).content.is_ok());
}
#[test]
fn newer_backend_notification_cancels_a_blocked_read() {
    let (runtime, authority) = fixture();
    authority.block_first.store(true, Ordering::Release);
    authority.generation.store(1, Ordering::Release);
    assert!(runtime.poll().is_none());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while authority.reads.load(Ordering::Acquire) == 0 {
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    authority.generation.store(2, Ordering::Release);
    assert!(delivered(&runtime).current());
    while !authority.cancelled_first.load(Ordering::Acquire) {
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert_eq!(authority.reads.load(Ordering::Acquire), 2);
}
#[test]
fn newer_backend_notification_revokes_a_ready_host_before_admission() {
    let (runtime, authority) = fixture();
    authority.generation.store(1, Ordering::Release);
    let older = delivered(&runtime);
    authority.generation.store(2, Ordering::Release);
    assert!(!older.current());
    assert!(!older.applicable(&runtime));
    let newer = delivered(&runtime);
    assert!(newer.current());
    assert!(!Arc::ptr_eq(
        older.content.as_ref().unwrap(),
        newer.content.as_ref().unwrap()
    ));
    assert_eq!(authority.reads.load(Ordering::Acquire), 2);
}
#[test]
fn contended_backend_work_cannot_delay_activation_revocation() {
    let (runtime, authority) = fixture();
    authority.generation.store(1, Ordering::Release);
    let older = delivered(&runtime);
    let guard = runtime.0.backend.get().unwrap().work.lock().unwrap();
    runtime.suspend();
    assert!(!older.current());
    runtime.activate();
    assert!(!older.current());
    drop(guard);
    assert!(delivered(&runtime).current());
    assert_eq!(authority.reads.load(Ordering::Acquire), 2);
}
#[test]
fn backend_queued_effect_cannot_cross_activation_boundary() {
    let (runtime, authority) = fixture();
    authority.generation.store(1, Ordering::Release);
    let update = delivered(&runtime);
    runtime.suspend();
    assert!(!update.current());
    assert!(runtime.poll().is_none());
    runtime.activate();
    assert!(!update.current());
}
