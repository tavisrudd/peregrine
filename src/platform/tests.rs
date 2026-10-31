use super::*;

#[cfg(unix)]
#[test]
fn notification_retries_interrupted() {
    struct InterruptedOnce(usize);
    impl std::io::Write for InterruptedOnce {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 += 1;
            assert_eq!(bytes, &[1]);
            if self.0 == 1 {
                Err(std::io::ErrorKind::Interrupted.into())
            } else {
                Ok(bytes.len())
            }
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut writer = InterruptedOnce(0);
    notify_write(&mut writer);
    assert_eq!(writer.0, 2);
}

#[cfg(unix)]
#[test]
fn notification_delivery_allocates_nothing() {
    use std::io::Read;
    let (mut reader, writer) = net::UnixStream::pair().unwrap();
    prepare_notification_socket(&writer).unwrap();
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..32 {
            notify_socket(&writer);
        }
    });
    assert_eq!(allocations, 0);
    let mut bytes = [0; 32];
    reader.read_exact(&mut bytes).unwrap();
    assert_eq!(bytes, [1; 32]);
}

#[cfg(unix)]
#[test]
fn notification_coalesces_full_socket_without_allocating() {
    use std::io::{Read, Write};
    let (mut reader, mut writer) = net::UnixStream::pair().unwrap();
    writer.set_nonblocking(true).unwrap();
    prepare_notification_socket(&writer).unwrap();
    loop {
        match writer.write(&[1; 1024]) {
            Ok(written) => assert!(written > 0),
            Err(error) => {
                assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
                break;
            }
        }
    }
    let ((), allocations) = crate::alloc_count::count_allocations(|| notify_socket(&writer));
    assert_eq!(allocations, 0);
    let mut byte = [0];
    assert_eq!(reader.read(&mut byte).unwrap(), 1);
    assert_eq!(byte, [1]);
}

#[cfg(unix)]
#[test]
fn notification_ignores_closed_peer_without_allocating() {
    use std::io::Write;
    if !crate::test_fixtures::run_isolated(
        "platform::tests::notification_ignores_closed_peer_without_allocating",
        |_| {},
    ) {
        return;
    }
    // SAFETY: this isolated child owns its SIGPIPE disposition.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    let (reader, mut writer) = net::UnixStream::pair().unwrap();
    prepare_notification_socket(&writer).unwrap();
    drop(reader);
    assert_eq!(
        writer.write(&[1]).unwrap_err().raw_os_error(),
        Some(libc::EPIPE)
    );
    let ((), allocations) = crate::alloc_count::count_allocations(|| notify_socket(&writer));
    assert_eq!(allocations, 0);
}
