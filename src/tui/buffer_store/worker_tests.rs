//! Disposition through the real worker transport, including unpolled failures.

#[cfg(test)]
mod tests {

    use super::super::*;
    use crate::{document::mode::ORG_MODE, tui::async_open::WorkerJob};
    use pere_syntax::prog::FUNDAMENTAL_MODE;
    use std::{sync::mpsc, time::Duration};

    const WAIT: Duration = Duration::from_secs(5);

    struct DropProbe(mpsc::Sender<()>);

    impl Drop for DropProbe {
        fn drop(&mut self) {
            let _ = self.0.send(());
        }
    }

    fn borrowed(store: &mut BufferStore) -> (CheckedOut<DropProbe>, RuntimeId, mpsc::Receiver<()>) {
        let (dropped, observe_drop) = mpsc::channel();
        let provider = store
            .register(
                Provisional {
                    key: ResourceKey(PathBuf::from("borrowed.org"), None),
                    payload: DropProbe(dropped),
                },
                &ORG_MODE,
            )
            .unwrap();
        let runtime = provider.lease.runtime();
        store.set_canonical(runtime.buffer).unwrap();
        let checked_out = provider.begin_work().ok().unwrap();
        (checked_out, runtime, observe_drop)
    }

    #[test]
    fn receiver_drop_disposes_borrowed_provider_without_polling() {
        let mut store = BufferStore::default();
        let (provider, runtime, dropped) = borrowed(&mut store);
        let (entered, observe_entry) = mpsc::channel();
        let (release, proceed) = mpsc::channel();
        let job = WorkerJob::spawn("Lease receiver drop", move |permit| {
            entered.send(()).unwrap();
            proceed.recv_timeout(WAIT).unwrap();
            assert!(permit.cancelled(), "dropping the actual job cancels it");
            Ok(provider)
        });
        observe_entry.recv_timeout(WAIT).unwrap();
        assert_eq!(store.validate(runtime), Ok(Availability::CheckedOut));
        drop(job);
        release.send(()).unwrap();
        // The receiver is already gone before the worker attempts its send. The
        // payload's drop follows the lease's drop, so no result polling is needed.
        dropped.recv_timeout(WAIT).unwrap();
        assert_eq!(store.validate(runtime), Err(IdentityError::InvalidBuffer));
        assert_eq!(
            store.canonical(&ResourceKey(PathBuf::from("borrowed.org"), None)),
            None
        );
    }

    #[test]
    fn worker_panic_disposes_borrowed_provider_without_polling() {
        let mut store = BufferStore::default();
        let (provider, runtime, dropped) = borrowed(&mut store);
        let job: WorkerJob<CheckedOut<DropProbe>> = WorkerJob::spawn("Lease panic", move |_| {
            let _provider = provider;
            panic!("deliberate borrowed-provider failure");
        });
        dropped.recv_timeout(WAIT).unwrap();
        assert_eq!(store.validate(runtime), Err(IdentityError::InvalidBuffer));
        drop(job);
    }

    #[test]
    fn polling_a_worker_result_does_not_return_provider_ownership() {
        let mut store = BufferStore::default();
        let (provider, runtime, dropped) = borrowed(&mut store);
        let job = WorkerJob::spawn("Lease success", move |_| Ok(provider));
        let deadline = std::time::Instant::now() + WAIT;
        let returned = loop {
            if let Some(result) = job.poll() {
                break result.unwrap();
            }
            assert!(
                std::time::Instant::now() < deadline,
                "worker did not finish"
            );
            std::thread::yield_now();
        };
        assert_eq!(store.validate(runtime), Ok(Availability::CheckedOut));
        store.validate_return(&returned).unwrap();
        let (lease, payload) = returned.into_install_parts();
        let installed = Registered { lease, payload };
        assert_eq!(store.validate(runtime), Ok(Availability::CheckedOut));
        store.commit_return(&installed.lease).unwrap();
        assert_eq!(store.validate(runtime), Ok(Availability::Ui));
        drop(installed);
        dropped.recv_timeout(WAIT).unwrap();
        assert_eq!(store.validate(runtime), Err(IdentityError::InvalidBuffer));
    }

    #[test]
    fn worker_disposal_after_session_store_drop_needs_no_callback() {
        let mut store = BufferStore::default();
        let (provider, _, dropped) = borrowed(&mut store);
        let (entered, observe_entry) = mpsc::channel();
        let (release, proceed) = mpsc::channel();
        let job = WorkerJob::spawn("Lease session drop", move |_| {
            entered.send(()).unwrap();
            proceed.recv_timeout(WAIT).unwrap();
            Ok(provider)
        });
        observe_entry.recv_timeout(WAIT).unwrap();
        drop(store);
        drop(job);
        release.send(()).unwrap();
        dropped.recv_timeout(WAIT).unwrap();
    }

    #[test]
    fn late_worker_disposal_cannot_retire_reopened_runtime() {
        let mut store = BufferStore::default();
        let (provider, original, dropped) = borrowed(&mut store);
        let alternate = store
            .add_interpretation(original.buffer, (), &FUNDAMENTAL_MODE)
            .unwrap();
        let alternate_runtime = alternate.lease.runtime();
        let (entered, observe_entry) = mpsc::channel();
        let (release, proceed) = mpsc::channel();
        let job = WorkerJob::spawn("Lease late disposal", move |_| {
            entered.send(()).unwrap();
            proceed.recv_timeout(WAIT).unwrap();
            Ok(provider)
        });
        observe_entry.recv_timeout(WAIT).unwrap();
        assert_eq!(store.validate(alternate_runtime), Ok(Availability::Ui));
        store.kill(original.buffer).unwrap();
        let reopened = store
            .register(
                Provisional {
                    key: ResourceKey(PathBuf::from("borrowed.org"), None),
                    payload: (),
                },
                &ORG_MODE,
            )
            .unwrap();
        let reopened_runtime = reopened.lease.runtime();
        assert_ne!(reopened_runtime.buffer, original.buffer);
        drop(alternate);
        drop(job);
        release.send(()).unwrap();
        dropped.recv_timeout(WAIT).unwrap();
        assert_eq!(store.validate(original), Err(IdentityError::InvalidBuffer));
        assert_eq!(
            store.validate(alternate_runtime),
            Err(IdentityError::InvalidBuffer)
        );
        assert_eq!(store.validate(reopened_runtime), Ok(Availability::Ui));
    }

    #[test]
    fn unpolled_worker_disposal_keeps_alternate_interpretation_live() {
        let mut store = BufferStore::default();
        let (provider, original, dropped) = borrowed(&mut store);
        let alternate = store
            .add_interpretation(original.buffer, (), &FUNDAMENTAL_MODE)
            .unwrap();
        let alternate_runtime = alternate.lease.runtime();
        let (entered, observe_entry) = mpsc::channel();
        let (release, proceed) = mpsc::channel();
        let job = WorkerJob::spawn("Lease alternate survivor", move |_| {
            entered.send(()).unwrap();
            proceed.recv_timeout(WAIT).unwrap();
            Ok(provider)
        });
        observe_entry.recv_timeout(WAIT).unwrap();
        drop(job);
        release.send(()).unwrap();
        dropped.recv_timeout(WAIT).unwrap();
        assert_eq!(store.validate(original), Err(IdentityError::InvalidRuntime));
        assert_eq!(store.validate(alternate_runtime), Ok(Availability::Ui));
        assert_eq!(
            store.canonical(&ResourceKey(PathBuf::from("borrowed.org"), None)),
            Some(original.buffer)
        );
        drop(alternate);
        assert_eq!(
            store.resource(original.buffer),
            Err(IdentityError::InvalidBuffer)
        );
    }
}
