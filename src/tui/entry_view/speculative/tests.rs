use super::*;
use crate::directory::DirectorySource;
use crate::entry_source::{EntryPolicy, EntryProjection, EntrySnapshot, OwnedSnapshot};
use crate::tui::buffer_store::{BufferStore, Provisional, ResourceKey};
use crate::tui::highlight_excerpt;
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
            &pere_syntax::prog::FUNDAMENTAL_MODE,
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

fn product(dropped: Option<mpsc::Sender<(std::thread::ThreadId, bool)>>) -> (BufferKey, Buffer) {
    use crate::tui::App;
    use crate::tui::entry_view::EntryWindow;
    use crate::tui::navigation::DocumentBuffer;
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
            _catalog: Option<&pere_core::mode::Catalog>,
            _: &WorkerPermit,
        ) -> Result<EntryProjection, String> {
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
            &DirectorySource {
                highlighter: highlight_excerpt,
            },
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
            assert!(
                cache
                    .take_ready(Key {
                        provider: &pere_syntax::prog::FUNDAMENTAL_MODE,
                        ..key
                    })
                    .is_none()
            );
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
    use crate::tui::{App, navigation::Navigation};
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
    for directory in [false, true] {
        let origin = key();
        let key = DirectoryKey {
            origin,
            parent: Some("/parent".into()),
            child: Some("/child".into()),
            policy: super::super::EntryPolicy::default(),
            root_policy: None,
            selection: (0, 0, 1),
            invocation: super::super::EntryInvocation::Buffer,
        };
        let mut cache = SpeculativeOpen::new(!directory);
        let (started, start) = mpsc::channel();
        let (cancelled, cancellation) = mpsc::channel();
        let wait = move |permit: &WorkerPermit| {
            started.send(()).unwrap();
            while !permit.cancelled() {
                std::thread::sleep(Duration::from_millis(1));
            }
            cancelled.send(()).unwrap();
        };
        if directory {
            cache.prepare_directories(key.clone(), move |permit| {
                wait(permit);
                Ok(Vec::new())
            });
        } else {
            cache.prepare(origin, move |permit| {
                wait(permit);
                Ok(None)
            });
        }
        start.recv_timeout(Duration::from_secs(3)).unwrap();
        if directory {
            assert!(
                cache
                    .take_directory(key, std::path::Path::new("/parent"))
                    .is_none()
            );
        } else {
            assert!(cache.take_ready(origin).is_none());
            assert!(!cache.should_prepare(origin));
        }
        cancellation.recv_timeout(Duration::from_secs(3)).unwrap();
    }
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
