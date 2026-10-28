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
    let mut scan = WorkerJob::spawn("release-test-result", move |_| Ok((payload, result_ticket)));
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
