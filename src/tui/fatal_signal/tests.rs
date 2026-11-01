use super::*;

#[test]
fn a_fatal_signal_is_recorded_not_fatal() {
    let handlers = FatalSignals::register();
    assert_eq!(received(), None);
    signal_hook::low_level::raise(libc::SIGTERM).unwrap();
    // The handler ran on this thread before `raise` returned.
    assert_eq!(received(), Some(libc::SIGTERM));
    drop(handlers);
    RECEIVED.store(0, Ordering::Release);
}
