use super::{poll, Slot};
use std::io::Write;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;

#[test]
fn timeout_readiness_hangup_and_disabled_slot() {
    let (reader, mut writer) = UnixStream::pair().unwrap();
    let mut slots = [
        Slot::new(Some(reader.as_fd()), libc::POLLIN),
        Slot::new(None, libc::POLLIN),
    ];
    assert_eq!(poll(&mut slots, 0).unwrap(), 0);
    assert_eq!(poll(&mut slots, 1).unwrap(), 0);
    writer.write_all(b"x").unwrap();
    assert_eq!(poll(&mut slots, -1).unwrap(), 1);
    assert_ne!(slots[0].revents & libc::POLLIN, 0);
    assert_eq!(slots[1].revents, 0);
    slots[0].events = 0;
    drop(writer);
    assert_eq!(poll(&mut slots, 5000).unwrap(), 1);
    assert_ne!(slots[0].revents & libc::POLLHUP, 0);
    assert_eq!(slots[1].revents, 0);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            assert_eq!(poll(&mut slots, 0).unwrap(), 1);
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn interrupted_is_returned_to_the_caller() {
    const CHILD: &str = "PERE_POLL_INTERRUPTED_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "platform::poll::tests::interrupted_is_returned_to_the_caller",
            ])
            .env(CHILD, "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    extern "C" fn handle(_: libc::c_int) {}
    // SAFETY: a zeroed sigaction is initialized below; this process is isolated.
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    action.sa_sigaction = handle as *const () as usize;
    // SAFETY: action and its mask are valid, and the handler has C signal ABI.
    unsafe {
        libc::sigemptyset(&mut action.sa_mask);
        assert_eq!(
            libc::sigaction(libc::SIGUSR1, &action, std::ptr::null_mut()),
            0
        );
    }
    // SAFETY: pthread_self returns the current live thread's identity.
    let thread = unsafe { libc::pthread_self() };
    let finished = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let sender_finished = finished.clone();
    let sender = std::thread::spawn(move || {
        while !sender_finished.load(std::sync::atomic::Ordering::Acquire) {
            std::thread::sleep(std::time::Duration::from_millis(10));
            // SAFETY: the target thread is alive until this thread is joined.
            assert_eq!(unsafe { libc::pthread_kill(thread, libc::SIGUSR1) }, 0);
        }
    });
    let mut slots = [];
    let result = poll(&mut slots, 1000);
    finished.store(true, std::sync::atomic::Ordering::Release);
    sender.join().unwrap();
    let error = result.unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::Interrupted);
}
