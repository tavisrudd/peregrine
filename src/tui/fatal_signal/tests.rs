use super::*;

#[test]
fn a_fatal_signal_is_recorded_not_fatal() {
    let handlers = FatalSignals::register();
    assert_eq!(received(), None);
    // SAFETY: raising a signal this process handles touches no memory.
    unsafe {
        libc::raise(libc::SIGTERM);
    }
    // The handler ran on this thread before `raise` returned.
    assert_eq!(received(), Some(libc::SIGTERM));
    drop(handlers);
    RECEIVED.store(0, Ordering::Release);
}
