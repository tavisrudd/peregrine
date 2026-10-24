//! UI results have one publication boundary: enqueue, then ring the session.
//! Receivers cannot be constructed from an unnotified channel. Owner bits name
//! work for diagnostics; the publication generation establishes readiness.
use crate::wake::NotificationContext;
use std::{
    fmt,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc, Arc,
    },
    time::Duration,
};

enum Sender<T> {
    Unbounded(mpsc::Sender<T>),
    Bounded(mpsc::SyncSender<T>),
}
struct Publication {
    context: NotificationContext,
    bit: u64,
    senders: AtomicUsize,
    receiving: AtomicBool,
    pending: AtomicUsize,
}
impl Publication {
    fn notify(&self) {
        self.context.publish(self.bit);
    }
}
/// Publishing a payload obliges notification even if owner metadata unwinds.
struct RingOnDrop<'a>(&'a Publication);
impl Drop for RingOnDrop<'_> {
    fn drop(&mut self) {
        self.0.notify();
    }
}
pub(crate) struct UiSender<T> {
    sender: Option<Sender<T>>,
    publication: Arc<Publication>,
}
pub(crate) struct UiReceiver<T> {
    receiver: mpsc::Receiver<T>,
    publication: Arc<Publication>,
}
pub(crate) fn ui_channel<T>(bit: u64) -> (UiSender<T>, UiReceiver<T>) {
    let (sender, receiver) = mpsc::channel();
    pair(Sender::Unbounded(sender), receiver, bit)
}
pub(crate) fn ui_sync_channel<T>(capacity: usize, bit: u64) -> (UiSender<T>, UiReceiver<T>) {
    let (sender, receiver) = mpsc::sync_channel(capacity);
    pair(Sender::Bounded(sender), receiver, bit)
}
fn pair<T>(
    sender: Sender<T>,
    receiver: mpsc::Receiver<T>,
    bit: u64,
) -> (UiSender<T>, UiReceiver<T>) {
    let publication = Arc::new(Publication {
        context: NotificationContext::capture(),
        bit,
        senders: AtomicUsize::new(1),
        receiving: AtomicBool::new(true),
        pending: AtomicUsize::new(0),
    });
    (
        UiSender {
            sender: Some(sender),
            publication: Arc::clone(&publication),
        },
        UiReceiver {
            receiver,
            publication,
        },
    )
}
impl<T> Clone for UiSender<T> {
    fn clone(&self) -> Self {
        self.publication.senders.fetch_add(1, Ordering::Relaxed);
        Self {
            sender: Some(match self.sender.as_ref().expect("live sender") {
                Sender::Unbounded(sender) => Sender::Unbounded(sender.clone()),
                Sender::Bounded(sender) => Sender::Bounded(sender.clone()),
            }),
            publication: Arc::clone(&self.publication),
        }
    }
}
impl<T> fmt::Debug for UiSender<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UiSender").finish_non_exhaustive()
    }
}
impl<T> UiSender<T> {
    #[cfg(test)]
    pub(crate) fn send(&self, value: T) -> Result<(), mpsc::SendError<T>> {
        self.publish(value)
    }
    /// A collection optimization, never an input-wait readiness predicate.
    pub(crate) fn has_pending(&self) -> bool {
        self.publication.pending.load(Ordering::Acquire) != 0
    }
    pub(crate) fn publish(&self, value: T) -> Result<(), mpsc::SendError<T>> {
        self.publish_with(value, || {})
    }
    /// Owner metadata belongs to the same publication: make it visible before
    /// the doorbell can cause collection, including a service generation gate.
    pub(crate) fn publish_with(
        &self,
        value: T,
        committed: impl FnOnce(),
    ) -> Result<(), mpsc::SendError<T>> {
        self.publication.pending.fetch_add(1, Ordering::Release);
        let result = match self.sender.as_ref().expect("live sender") {
            Sender::Unbounded(sender) => sender.send(value),
            Sender::Bounded(sender) => sender.send(value),
        };
        if let Err(error) = result {
            self.publication.pending.fetch_sub(1, Ordering::Relaxed);
            return Err(error);
        }
        let _ring = RingOnDrop(&self.publication);
        committed();
        Ok(())
    }
    pub(crate) fn try_publish(&self, value: T) -> Result<(), mpsc::TrySendError<T>> {
        self.try_publish_with(value, || {})
    }
    pub(crate) fn try_publish_with(
        &self,
        value: T,
        committed: impl FnOnce(),
    ) -> Result<(), mpsc::TrySendError<T>> {
        self.publication.pending.fetch_add(1, Ordering::Release);
        let result = match self.sender.as_ref().expect("live sender") {
            Sender::Unbounded(sender) => sender
                .send(value)
                .map_err(|e| mpsc::TrySendError::Disconnected(e.0)),
            Sender::Bounded(sender) => sender.try_send(value),
        };
        if let Err(error) = result {
            self.publication.pending.fetch_sub(1, Ordering::Relaxed);
            return Err(error);
        }
        let _ring = RingOnDrop(&self.publication);
        committed();
        Ok(())
    }
}
impl<T> Drop for UiSender<T> {
    fn drop(&mut self) {
        if self.publication.senders.fetch_sub(1, Ordering::AcqRel) == 1
            && self.publication.receiving.load(Ordering::Acquire)
        {
            // Drop the transport sender before notifying disconnection. Keeping
            // the final sender alive here would let collection observe Empty.
            drop(self.sender.take());
            self.publication.notify();
        }
    }
}
impl<T> UiReceiver<T> {
    fn received(&self, value: T) -> T {
        self.publication.pending.fetch_sub(1, Ordering::Relaxed);
        if self.publication.context.drained() {
            crate::event_trace::record_work(
                crate::event_trace::WorkKind::Collected,
                self.publication.bit,
            );
        }
        value
    }
    pub(crate) fn try_recv(&self) -> Result<T, mpsc::TryRecvError> {
        self.receiver.try_recv().map(|value| self.received(value))
    }
    pub(crate) fn recv(&self) -> Result<T, mpsc::RecvError> {
        self.receiver.recv().map(|value| self.received(value))
    }
    pub(crate) fn recv_timeout(&self, timeout: Duration) -> Result<T, mpsc::RecvTimeoutError> {
        self.receiver
            .recv_timeout(timeout)
            .map(|value| self.received(value))
    }
    pub(crate) fn try_iter(&self) -> impl Iterator<Item = T> + '_ {
        std::iter::from_fn(|| self.try_recv().ok())
    }
}
impl<T> Drop for UiReceiver<T> {
    fn drop(&mut self) {
        self.publication.receiving.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
    #[test]
    fn channel_created_before_input_targets_the_session_when_it_starts() {
        let (send, receive) = ui_channel(crate::wake::MODE_RESULTS);
        let wake = crate::wake::UiWake::new().unwrap();
        let before = wake.notifier.publications();
        std::thread::spawn(move || send.publish(42).unwrap())
            .join()
            .unwrap();
        assert!(wake.notifier.publications() > before);
        assert_ne!(wake.notifier.worker_bits() & crate::wake::MODE_RESULTS, 0);
        assert_eq!(receive.try_recv(), Ok(42));
    }

    #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
    #[test]
    fn owner_metadata_precedes_the_doorbell_and_disconnect_is_a_publication() {
        let wake = crate::wake::UiWake::new().unwrap();
        let (send, receive) = ui_channel(0);
        let generation = wake.notifier.publications();
        send.publish_with(1, || {
            assert_eq!(wake.notifier.publications(), generation);
            assert_eq!(receive.try_recv(), Ok(1));
        })
        .unwrap();
        assert!(wake.notifier.publications() > generation);
        let generation = wake.notifier.publications();
        drop(send);
        assert!(wake.notifier.publications() > generation);
        assert_eq!(receive.try_recv(), Err(mpsc::TryRecvError::Disconnected));
    }

    #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
    #[test]
    fn metadata_unwind_cannot_strand_an_enqueued_result() {
        let wake = crate::wake::UiWake::new().unwrap();
        let (send, receive) = ui_channel(crate::wake::MODE_RESULTS);
        let _still_alive = send.clone();
        let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = send.publish_with(42, || panic!("scripted metadata failure"));
        }));
        assert!(failed.is_err());
        assert_ne!(wake.notifier.worker_bits() & crate::wake::MODE_RESULTS, 0);
        assert_eq!(receive.try_recv(), Ok(42));
    }
}
