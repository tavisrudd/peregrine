//! Release allocator pages only after the picker's final listing owner retires.

use crate::worker::{WorkerJob, WorkerPermit};
use std::sync::Arc;

pub(super) struct Ticket(Arc<Release>);

impl Clone for Ticket {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl Ticket {
    pub(super) fn new() -> Self {
        Self(Arc::new(Release {
            #[cfg(test)]
            observer: None,
        }))
    }

    #[cfg(test)]
    pub(super) fn with_observer(
        observer: impl FnOnce(Observation) + Send + Sync + 'static,
    ) -> Self {
        Self(Arc::new(Release {
            observer: Some(Box::new(observer)),
        }))
    }
}

struct Release {
    #[cfg(test)]
    observer: Option<Box<dyn FnOnce(Observation) + Send + Sync>>,
}

#[cfg(test)]
pub(super) struct Observation {
    pub(super) worker: bool,
    pub(super) trim_attempted: bool,
}

impl Drop for Release {
    fn drop(&mut self) {
        let worker = WorkerPermit::current().is_some();
        // Unit tests observe this hook's eligibility without trimming the
        // allocator shared by unrelated parallel tests. RSS checks use releases.
        #[cfg(all(not(test), target_os = "linux", target_env = "gnu"))]
        if worker {
            // glibc owns these arenas; this call releases free pages, without
            // invalidating live allocations. Its arena locks stay off the UI.
            unsafe { libc::malloc_trim(0) };
        }
        #[cfg(test)]
        if let Some(observer) = self.observer.take() {
            observer(Observation {
                worker,
                trim_attempted: worker && cfg!(all(target_os = "linux", target_env = "gnu")),
            });
        }
        #[cfg(not(any(test, all(target_os = "linux", target_env = "gnu"))))]
        let _ = worker;
    }
}

/// Destruction is mandatory even when the returned worker handle is cancelled.
/// If thread creation fails, the closure deallocates normally on its caller;
/// the ticket's worker check prevents an inline allocator trim in that fallback.
pub(super) fn retire<T: Send + 'static>(value: T, ticket: Ticket) {
    if WorkerPermit::current().is_some() {
        drop(value);
        drop(ticket);
        return;
    }
    drop(WorkerJob::spawn("file-picker-retire", move |_| {
        drop(value);
        drop(ticket);
        Ok(())
    }));
}

#[cfg(test)]
mod tests {
    use super::{retire, Observation, Ticket};
    use crate::worker::WorkerJob;
    use std::sync::{mpsc, Arc};

    fn observed(payload: &Arc<()>) -> (Ticket, mpsc::Receiver<Observation>) {
        let weak = Arc::downgrade(payload);
        let (send, receive) = mpsc::channel();
        let ticket = Ticket::with_observer(move |observation| {
            assert!(weak.upgrade().is_none(), "payload must drop before release");
            send.send(observation).unwrap();
        });
        (ticket, receive)
    }

    fn assert_worker_release(observation: Observation) {
        assert!(observation.worker);
        assert_eq!(
            observation.trim_attempted,
            cfg!(all(target_os = "linux", target_env = "gnu"))
        );
    }

    #[test]
    fn retirement_drops_payload_before_single_worker_release() {
        let payload = Arc::new(());
        let (ticket, receive) = observed(&payload);
        retire(payload, ticket);
        assert_worker_release(receive.recv().unwrap());
        assert!(matches!(receive.recv(), Err(mpsc::RecvError)));
    }

    #[test]
    fn superseded_scan_owner_delays_release_until_its_payload_drops() {
        let payload = Arc::new(());
        let (ticket, receive) = observed(&payload);
        let scan_ticket = ticket.clone();
        let (continue_scan, wait) = mpsc::channel();
        let scan = WorkerJob::spawn("release-test-scan", move |_| {
            wait.recv().unwrap();
            drop(payload);
            drop(scan_ticket);
            Ok(())
        });
        retire((), ticket);
        // The blocked scan owns the final ticket regardless of close timing.
        assert!(matches!(receive.try_recv(), Err(mpsc::TryRecvError::Empty)));
        continue_scan.send(()).unwrap();
        scan.wait_result().unwrap();
        assert_worker_release(receive.recv().unwrap());
    }

    #[test]
    fn queued_result_keeps_release_ticket_until_retired() {
        let payload = Arc::new(());
        let (ticket, receive) = observed(&payload);
        let result_ticket = ticket.clone();
        let mut scan =
            WorkerJob::spawn("release-test-result", move |_| Ok((payload, result_ticket)));
        scan.wait_ready();
        assert!(matches!(receive.try_recv(), Err(mpsc::TryRecvError::Empty)));
        retire(scan, ticket);
        assert_worker_release(receive.recv().unwrap());
    }

    #[test]
    fn final_owner_on_ui_deallocates_without_allocator_trim() {
        let payload = Arc::new(());
        let (ticket, receive) = observed(&payload);
        drop(payload);
        drop(ticket);
        let observation = receive.recv().unwrap();
        assert!(!observation.worker);
        assert!(!observation.trim_attempted);
    }
}
