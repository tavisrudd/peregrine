//! One provisional provider preparation, owned by the session navigation state.
//! A foreground request never waits for speculative work or admits it directly.

use super::{Buffer, BufferKey, Retired, ScreenSize, WindowRef, WorkerJob, WorkerPermit};
use crate::tui::buffer_store::RuntimeId;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::tui) struct Key {
    pub runtime: RuntimeId,
    pub provider: &'static crate::mode::MajorMode,
    pub window: WindowRef,
    pub size: ScreenSize,
    pub theme: u64,
}

/// A completed factory product retains worker retirement until foreground work
/// validates its facts. This value has never been admitted to the registry.
pub(in crate::tui) struct Prepared {
    value: Retired<(BufferKey, Buffer)>,
    context: Option<crate::event_trace::Context>,
}
impl Prepared {
    pub(in crate::tui) fn into_inner(self, _permit: &WorkerPermit) -> (BufferKey, Buffer) {
        if let (Some(context), Some(target)) = (crate::event_trace::current(), self.context) {
            crate::event_trace::emit(crate::event_trace::Record::Link { context, target });
        }
        self.value.into_inner()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(in crate::tui) struct DirectoryKey {
    pub origin: Key,
    pub parent: Option<std::path::PathBuf>,
    pub child: Option<std::path::PathBuf>,
    pub policy: super::EntryPolicy,
    pub root_policy: Option<super::super::root_policy::RootPolicy>,
    pub selection: (u64, u64, usize),
    pub invocation: super::EntryInvocation,
}

pub(in crate::tui) struct DirectoryRef<'a> {
    pub origin: Key,
    pub parent: Option<&'a std::path::Path>,
    pub child: Option<&'a std::path::Path>,
    pub policy: super::EntryPolicy,
    pub root_policy: Option<&'a super::super::root_policy::RootPolicy>,
    pub selection: (u64, u64, usize),
    pub invocation: super::EntryInvocation,
}
impl DirectoryRef<'_> {
    fn matches(&self, key: &DirectoryKey) -> bool {
        self.origin == key.origin
            && self.parent == key.parent.as_deref()
            && self.child == key.child.as_deref()
            && self.policy == key.policy
            && self.root_policy == key.root_policy.as_ref()
            && self.selection == key.selection
            && self.invocation == key.invocation
    }
    pub fn owned(&self) -> DirectoryKey {
        DirectoryKey {
            origin: self.origin,
            parent: self.parent.map(std::path::Path::to_owned),
            child: self.child.map(std::path::Path::to_owned),
            policy: self.policy,
            root_policy: self.root_policy.cloned(),
            selection: self.selection,
            invocation: self.invocation,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
enum RequestKey {
    Project(Key),
    Directory(DirectoryKey),
}

type Products = Vec<(Option<std::path::PathBuf>, Prepared)>;
pub(in crate::tui) type RawProducts = Vec<(Option<std::path::PathBuf>, (BufferKey, Buffer))>;
struct Ticket {
    key: RequestKey,
    job: WorkerJob<Products>,
}

pub(in crate::tui) struct SpeculativeOpen {
    enabled: bool,
    attempted: Option<RequestKey>,
    ticket: Option<Ticket>,
}

impl SpeculativeOpen {
    #[cfg(test)]
    pub(in crate::tui) fn has_ticket_for_test(&self) -> bool {
        self.ticket.is_some()
    }
    #[cfg(test)]
    pub(in crate::tui) fn wait_ready_for_test(&mut self) {
        self.ticket
            .as_mut()
            .expect("speculative ticket")
            .job
            .wait_ready();
    }
    #[cfg(test)]
    pub(in crate::tui) fn snapshot_for_test(
        &mut self,
        root: &std::path::Path,
    ) -> super::OwnedSnapshot {
        let ticket = self.ticket.as_mut().expect("speculative ticket");
        let mut products = ticket
            .job
            .poll()
            .expect("ready result")
            .expect("preparation");
        let (_, prepared) = products
            .iter_mut()
            .find(|(target, _)| target.as_deref() == Some(root))
            .expect("target product");
        let snapshot = prepared.value.1.entry_window().unwrap().snapshot.clone();
        let (job, sender) = WorkerJob::expired_for_test();
        assert!(sender.send(Ok(products)).is_ok());
        ticket.job = job;
        snapshot
    }
    pub(in crate::tui) fn new(enabled: bool) -> Self {
        Self {
            enabled,
            attempted: None,
            ticket: None,
        }
    }

    pub(in crate::tui) fn enabled(&self) -> bool {
        self.enabled
    }

    fn reconcile_request(&mut self, current: Option<&RequestKey>) {
        if self.attempted.as_ref() != current {
            self.ticket = None;
            self.attempted = None;
        }
    }

    pub(in crate::tui) fn reconcile(&mut self, current: Option<Key>) {
        self.reconcile_request(current.map(RequestKey::Project).as_ref());
    }

    pub(in crate::tui) fn should_prepare(&self, key: Key) -> bool {
        self.enabled && self.attempted.as_ref() != Some(&RequestKey::Project(key))
    }

    fn start(
        &mut self,
        key: RequestKey,
        work: impl FnOnce(&WorkerPermit) -> Result<RawProducts, String> + Send + 'static,
    ) {
        self.attempted = Some(key.clone());
        self.ticket = Some(Ticket {
            key,
            job: WorkerJob::spawn("entry-prefetch", move |permit| {
                permit.check()?;
                let context = crate::event_trace::current();
                work(permit).map(|values| {
                    values
                        .into_iter()
                        .map(|(root, value)| {
                            (
                                root,
                                Prepared {
                                    value: Retired::new(value),
                                    context,
                                },
                            )
                        })
                        .collect()
                })
            }),
        });
    }

    pub(in crate::tui) fn prepare(
        &mut self,
        key: Key,
        work: impl FnOnce(&WorkerPermit) -> Result<Option<(BufferKey, Buffer)>, String> + Send + 'static,
    ) {
        if self.should_prepare(key) {
            self.start(RequestKey::Project(key), move |permit| {
                Ok(work(permit)?
                    .into_iter()
                    .map(|value| (None, value))
                    .collect())
            });
        }
    }

    fn take(&mut self, key: &RequestKey, root: Option<&std::path::Path>) -> Option<Prepared> {
        self.reconcile_request(Some(key));
        self.attempted = Some(key.clone());
        let ticket = self.ticket.take()?;
        if &ticket.key != key {
            return None;
        }
        let mut products = ticket.job.poll()?.ok()?;
        let index = products
            .iter()
            .position(|(candidate, _)| candidate.as_deref() == root)?;
        Some(products.swap_remove(index).1)
    }

    pub(in crate::tui) fn take_ready(&mut self, key: Key) -> Option<Prepared> {
        if !self.enabled {
            return None;
        }
        self.take(&RequestKey::Project(key), None)
    }

    pub(in crate::tui) fn directory_matches(&self, key: &DirectoryRef<'_>) -> bool {
        self.attempted.as_ref().is_some_and(
            |attempt| matches!(attempt, RequestKey::Directory(old) if key.matches(old)),
        )
    }

    pub(in crate::tui) fn prepare_directories(
        &mut self,
        key: DirectoryKey,
        work: impl FnOnce(&WorkerPermit) -> Result<RawProducts, String> + Send + 'static,
    ) {
        let request = RequestKey::Directory(key);
        self.reconcile_request(Some(&request));
        if self.attempted.is_none() {
            self.start(request, work);
        }
    }

    pub(in crate::tui) fn take_directory(
        &mut self,
        key: DirectoryKey,
        root: &std::path::Path,
    ) -> Option<Prepared> {
        self.take(&RequestKey::Directory(key), Some(root))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::buffer_store::{BufferStore, Provisional, ResourceKey};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    fn key() -> Key {
        let mut store = BufferStore::default();
        let registered = store
            .register(
                Provisional {
                    key: ResourceKey("/speculative-origin.rs".into(), None),
                    payload: (),
                },
                &crate::mode::FUNDAMENTAL_MODE,
            )
            .unwrap();
        Key {
            runtime: registered.lease.runtime(),
            provider: &crate::mode::DIRECTORY_MODE,
            window: WindowRef::PRIMARY,
            size: ScreenSize {
                width: 100,
                height: 30,
            },
            theme: 1,
        }
    }

    fn product(
        dropped: Option<mpsc::Sender<(std::thread::ThreadId, bool)>>,
    ) -> (BufferKey, Buffer) {
        use crate::tui::entry_view::{EntryPolicy, EntrySnapshot, EntryWindow, OwnedSnapshot};
        use crate::tui::navigation::DocumentBuffer;
        use crate::tui::App;
        use std::path::Path;
        use std::sync::Arc;
        struct Probe(mpsc::Sender<(std::thread::ThreadId, bool)>);
        impl EntrySnapshot for Probe {
            fn root(&self) -> &Path {
                Path::new("/speculative-prepared")
            }
            fn prepare(
                &self,
                _: &str,
                _: usize,
                _: Option<&Path>,
                _: &WorkerPermit,
            ) -> Result<crate::tui::entry_view::EntryProjection, String> {
                Err("test snapshot never projects".into())
            }
        }
        impl Drop for Probe {
            fn drop(&mut self) {
                let _ = self.0.send((
                    std::thread::current().id(),
                    WorkerPermit::current().is_some(),
                ));
            }
        }
        let path = Path::new("/speculative-prepared.org");
        let mut app = App::new("* Prepared\n", path, 100, 30);
        let document = app.buffer.prepared_document().clone();
        if let Some(dropped) = dropped {
            app.entries = Some(EntryWindow::from_snapshot(
                &crate::directory::DirectorySource,
                &crate::mode::DIRECTORY_MODE,
                OwnedSnapshot::new(Arc::new(Probe(dropped))),
                EntryPolicy::default(),
                None,
            ));
        }
        (
            (path.to_owned(), None),
            Buffer::Document(Box::new(DocumentBuffer::new(app, document))),
        )
    }

    #[test]
    fn ready_product_transfers_once_and_stale_ready_product_retires_on_worker() {
        for disposition in ["consume", "stale", "other-provider"] {
            let key = key();
            let mut cache = SpeculativeOpen::new(true);
            let (send, receive) = mpsc::channel();
            cache.prepare(key, move |_| Ok(Some(product(Some(send)))));
            cache.ticket.as_mut().unwrap().job.wait_ready();
            if disposition == "stale" {
                cache.reconcile(None);
            } else if disposition == "other-provider" {
                assert!(cache
                    .take_ready(Key {
                        provider: &crate::mode::FUNDAMENTAL_MODE,
                        ..key
                    })
                    .is_none());
            } else {
                let prepared = cache.take_ready(key).expect("ready ticket");
                assert!(cache.take_ready(key).is_none());
                let mut consumer = WorkerJob::spawn("speculative-consumer", move |permit| {
                    drop(prepared.into_inner(permit));
                    Ok(())
                });
                consumer.wait_ready();
            }
            let (thread, worker_owned) = receive.recv_timeout(Duration::from_secs(3)).unwrap();
            assert_ne!(thread, std::thread::current().id());
            assert!(worker_owned);
        }
    }

    #[test]
    fn unchanged_enabled_postpresent_reuses_copy_key_without_allocating() {
        use crate::tui::{navigation::Navigation, App};
        use std::path::Path;
        let path = Path::new("/speculative-origin.org");
        let mut nav = Navigation::new(
            App::new("* Origin\n", path, 100, 30),
            None,
            false,
            path.to_owned(),
        );
        nav.entry_prefetch = SpeculativeOpen::new(true);
        let size = ScreenSize {
            width: 100,
            height: 30,
        };
        let key = nav.entry_prefetch_key(size).unwrap();
        nav.entry_prefetch.attempted = Some(RequestKey::Project(key));
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..128 {
                nav.after_entry_present(size);
            }
        });
        assert_eq!(allocations, 0);
        assert!(nav.entry_prefetch.ticket.is_none());
    }

    #[test]
    fn foreground_extraction_keeps_its_own_context_and_suppression_is_retained() {
        for suppressed in [false, true] {
            let key = key();
            let mut cache = SpeculativeOpen::new(true);
            let warm = crate::event_trace::Context::root(crate::event_trace::new_event_id());
            {
                let _context = crate::event_trace::context_guard(warm);
                let _suppression = suppressed.then(crate::event_trace::suppress);
                cache.prepare(key, |_| Ok(Some(product(None))));
            }
            cache.ticket.as_mut().unwrap().job.wait_ready();
            let prepared = cache.take_ready(key).unwrap();
            assert_eq!(
                prepared.context.map(|context| context.event_id),
                (!suppressed).then_some(warm.event_id)
            );
            let foreground = crate::event_trace::Context::root(crate::event_trace::new_event_id());
            let _context = crate::event_trace::context_guard(foreground);
            let mut consumer = WorkerJob::spawn("speculative-foreground-context", move |permit| {
                let before = crate::event_trace::current();
                assert_eq!(before.unwrap().event_id, foreground.event_id);
                drop(prepared.into_inner(permit));
                assert_eq!(crate::event_trace::current(), before);
                Ok(())
            });
            consumer.wait_ready();
            consumer.poll().unwrap().unwrap();
        }
    }

    #[test]
    fn disabled_prefetch_and_unchanged_reconciliation_allocate_nothing() {
        let key = key();
        let mut cache = SpeculativeOpen::new(false);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..128 {
                cache.reconcile(Some(key));
                assert!(!cache.should_prepare(key));
                assert!(cache.take_ready(key).is_none());
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn pending_foreground_miss_cancels_without_waiting_or_retrying() {
        let key = key();
        let mut cache = SpeculativeOpen::new(true);
        let (started, start) = mpsc::channel();
        let (cancelled, cancellation) = mpsc::channel();
        cache.prepare(key, move |permit| {
            started.send(()).unwrap();
            while !permit.cancelled() {
                std::thread::sleep(Duration::from_millis(1));
            }
            cancelled.send(()).unwrap();
            Ok(None)
        });
        start.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(cache.take_ready(key).is_none());
        assert!(!cache.should_prepare(key));
        cancellation.recv_timeout(Duration::from_secs(3)).unwrap();
    }

    #[test]
    fn pending_directory_request_cancels_without_waiting() {
        let mut cache = SpeculativeOpen::new(false);
        let key = DirectoryKey {
            origin: key(),
            parent: Some("/parent".into()),
            child: Some("/child".into()),
            policy: super::super::EntryPolicy::default(),
            root_policy: None,
            selection: (0, 0, 1),
            invocation: super::super::EntryInvocation::Buffer,
        };
        let (started, start) = mpsc::channel();
        let (cancelled, cancellation) = mpsc::channel();
        cache.prepare_directories(key.clone(), move |permit| {
            started.send(()).unwrap();
            while !permit.cancelled() {
                std::thread::sleep(Duration::from_millis(1));
            }
            cancelled.send(()).unwrap();
            Ok(Vec::new())
        });
        start.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(cache
            .take_directory(key, std::path::Path::new("/parent"))
            .is_none());
        cancellation.recv_timeout(Duration::from_secs(3)).unwrap();
    }

    #[test]
    fn unsupported_completed_attempt_waits_for_a_new_key() {
        let key = key();
        let mut cache = SpeculativeOpen::new(true);
        cache.prepare(key, |_| Ok(None));
        cache.ticket.as_mut().unwrap().job.wait_ready();
        assert!(cache.take_ready(key).is_none());
        assert!(!cache.should_prepare(key));
        let changed = Key {
            theme: key.theme + 1,
            ..key
        };
        cache.reconcile(Some(changed));
        assert!(cache.should_prepare(changed));
        cache.reconcile(None);
        assert!(cache.should_prepare(key));
    }

    #[test]
    fn changed_or_closed_origin_cancels_pending_work() {
        for closed in [false, true] {
            let key = key();
            let mut cache = SpeculativeOpen::new(true);
            let (send, receive) = mpsc::channel();
            let (started, start) = mpsc::channel();
            cache.prepare(key, move |permit| {
                started.send(()).unwrap();
                let deadline = Instant::now() + Duration::from_secs(3);
                while !permit.cancelled() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(1));
                }
                send.send(permit.cancelled()).unwrap();
                Ok(None)
            });
            start.recv_timeout(Duration::from_secs(3)).unwrap();
            cache.reconcile((!closed).then_some(Key {
                size: ScreenSize {
                    width: 54,
                    ..key.size
                },
                ..key
            }));
            assert!(receive.recv_timeout(Duration::from_secs(3)).unwrap());
        }
    }
}
