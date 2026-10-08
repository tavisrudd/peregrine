#[cfg(feature = "libc")]
use std::os::unix::prelude::AsRawFd;
use std::{collections::VecDeque, io, os::unix::net::UnixStream, time::Duration};

#[cfg(not(feature = "libc"))]
use rustix::fd::{AsFd, AsRawFd};

use signal_hook::low_level::pipe;

use crate::event::timeout::PollTimeout;
use crate::event::Event;
use filedescriptor::{poll, pollfd, POLLIN};

#[cfg(feature = "event-stream")]
use crate::event::sys::Waker;
use crate::event::{source::EventSource, sys::unix::parse::parse_event, InternalEvent};
use crate::terminal::sys::file_descriptor::{tty_fd, FileDesc};

/// Holds a prototypical Waker and a receiver we can wait on when doing select().
#[cfg(feature = "event-stream")]
struct WakePipe {
    receiver: UnixStream,
    waker: Waker,
}

#[cfg(feature = "event-stream")]
impl WakePipe {
    fn new() -> io::Result<Self> {
        let (receiver, sender) = nonblocking_unix_pair()?;
        Ok(WakePipe {
            receiver,
            waker: Waker::new(sender),
        })
    }
}

// I (@zrzka) wasn't able to read more than 1_022 bytes when testing
// reading on macOS/Linux -> we don't need bigger buffer and 1k of bytes
// is enough.
const TTY_BUFFER_SIZE: usize = 1_024;

/// Round finite positive timeouts up because `poll(2)` accepts milliseconds.
/// A zero timeout remains zero so readiness probes stay nonblocking.
fn round_poll_timeout(timeout: Option<Duration>) -> Option<Duration> {
    timeout.map(|duration| {
        if duration.is_zero() {
            return Duration::ZERO;
        }

        // Keep the value representable by poll(2), and use Mio's safe limit
        // on 32-bit Linux where very long poll timeouts can behave as infinite.
        #[cfg(target_pointer_width = "32")]
        const MAX_POLL_MILLIS: u128 = 1_789_569;
        #[cfg(not(target_pointer_width = "32"))]
        const MAX_POLL_MILLIS: u128 = i32::MAX as u128;

        let rounded_millis = duration
            .checked_add(Duration::from_nanos(999_999))
            .unwrap_or(duration)
            .as_millis()
            .min(MAX_POLL_MILLIS);
        Duration::from_millis(rounded_millis as u64)
    })
}

pub(crate) struct UnixInternalEventSource {
    parser: Parser,
    tty_buffer: [u8; TTY_BUFFER_SIZE],
    tty: FileDesc<'static>,
    winch_signal_receiver: UnixStream,
    #[cfg(feature = "event-stream")]
    wake_pipe: WakePipe,
}

fn nonblocking_unix_pair() -> io::Result<(UnixStream, UnixStream)> {
    let (receiver, sender) = UnixStream::pair()?;
    receiver.set_nonblocking(true)?;
    sender.set_nonblocking(true)?;
    Ok((receiver, sender))
}

impl UnixInternalEventSource {
    pub fn new() -> io::Result<Self> {
        UnixInternalEventSource::from_file_descriptor(tty_fd()?)
    }

    pub(crate) fn from_file_descriptor(input_fd: FileDesc<'static>) -> io::Result<Self> {
        Ok(UnixInternalEventSource {
            parser: Parser::default(),
            tty_buffer: [0u8; TTY_BUFFER_SIZE],
            tty: input_fd,
            winch_signal_receiver: {
                let (receiver, sender) = nonblocking_unix_pair()?;
                // Unregistering is unnecessary because EventSource is a singleton
                #[cfg(feature = "libc")]
                pipe::register(libc::SIGWINCH, sender)?;
                #[cfg(not(feature = "libc"))]
                pipe::register(rustix::process::Signal::WINCH.as_raw(), sender)?;
                receiver
            },
            #[cfg(feature = "event-stream")]
            wake_pipe: WakePipe::new()?,
        })
    }
}

/// read_complete reads from a non-blocking file descriptor
/// until the buffer is full or it would block.
///
/// Similar to `std::io::Read::read_to_end`, except this function
/// only fills the given buffer and does not read beyond that.
fn read_complete(fd: &FileDesc, buf: &mut [u8]) -> io::Result<usize> {
    loop {
        match fd.read(buf) {
            Ok(x) => return Ok(x),
            Err(e) => match e.kind() {
                io::ErrorKind::WouldBlock => return Ok(0),
                io::ErrorKind::Interrupted => continue,
                _ => return Err(e),
            },
        }
    }
}

impl EventSource for UnixInternalEventSource {
    fn try_read(&mut self, timeout: Option<Duration>) -> io::Result<Option<InternalEvent>> {
        let timeout = PollTimeout::new(timeout);
        let mut first_poll = true;

        fn make_pollfd<F: AsRawFd>(fd: &F) -> pollfd {
            pollfd {
                fd: fd.as_raw_fd(),
                events: POLLIN,
                revents: 0,
            }
        }

        #[cfg(not(feature = "event-stream"))]
        let mut fds = [
            make_pollfd(&self.tty),
            make_pollfd(&self.winch_signal_receiver),
        ];

        #[cfg(feature = "event-stream")]
        let mut fds = [
            make_pollfd(&self.tty),
            make_pollfd(&self.winch_signal_receiver),
            make_pollfd(&self.wake_pipe.receiver),
        ];

        loop {
            // check if there are buffered events from the last read
            if let Some(event) = self.parser.next() {
                return Ok(Some(event));
            }
            if !first_poll && timeout.elapsed() {
                return Ok(None);
            }
            first_poll = false;
            match poll(&mut fds, round_poll_timeout(timeout.leftover())) {
                Err(filedescriptor::Error::Poll(e)) | Err(filedescriptor::Error::Io(e)) => {
                    match e.kind() {
                        // retry on EINTR
                        io::ErrorKind::Interrupted => {
                            if timeout.elapsed() {
                                return Ok(None);
                            }
                            continue;
                        }
                        _ => return Err(e),
                    }
                }
                Err(e) => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::Other,
                        format!("got unexpected error while polling: {:?}", e),
                    ))
                }
                Ok(_) => (),
            };
            if fds[0].revents & POLLIN != 0 {
                // The TTY can be blocking (VMIN=1). Read once per readiness
                // result so a fragmented escape or UTF-8 sequence cannot
                // block past the caller's timeout while waiting for more bytes.
                let read_count = match self.tty.read(&mut self.tty_buffer) {
                    Ok(read_count) => read_count,
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => 0,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                        if timeout.elapsed() {
                            return Ok(None);
                        }
                        continue;
                    }
                    Err(error) => return Err(error),
                };
                if read_count > 0 {
                    self.parser.advance(
                        &self.tty_buffer[..read_count],
                        read_count == TTY_BUFFER_SIZE,
                    );
                }

                if let Some(event) = self.parser.next() {
                    return Ok(Some(event));
                }
            }
            if fds[1].revents & POLLIN != 0 {
                #[cfg(feature = "libc")]
                let fd = FileDesc::new(self.winch_signal_receiver.as_raw_fd(), false);
                #[cfg(not(feature = "libc"))]
                let fd = FileDesc::Borrowed(self.winch_signal_receiver.as_fd());
                // drain the pipe
                while read_complete(&fd, &mut [0; 1024])? != 0 {}
                // TODO Should we remove tput?
                //
                // This can take a really long time, because terminal::size can
                // launch new process (tput) and then it parses its output. It's
                // not a really long time from the absolute time point of view, but
                // it's a really long time from the mio, async-std/tokio executor, ...
                // point of view.
                let new_size = crate::terminal::size()?;
                return Ok(Some(InternalEvent::Event(Event::Resize(
                    new_size.0, new_size.1,
                ))));
            }

            #[cfg(feature = "event-stream")]
            if fds[2].revents & POLLIN != 0 {
                #[cfg(feature = "libc")]
                let fd = FileDesc::new(self.wake_pipe.receiver.as_raw_fd(), false);
                #[cfg(not(feature = "libc"))]
                let fd = FileDesc::Borrowed(self.wake_pipe.receiver.as_fd());
                // drain the pipe
                while read_complete(&fd, &mut [0; 1024])? != 0 {}

                return Err(std::io::Error::new(
                    std::io::ErrorKind::Interrupted,
                    "Poll operation was woken up by `Waker::wake`",
                ));
            }

            if timeout.elapsed() {
                return Ok(None);
            }
        }
    }

    #[cfg(feature = "event-stream")]
    fn waker(&self) -> Waker {
        self.wake_pipe.waker.clone()
    }
}

//
// Following `Parser` structure exists for two reasons:
//
//  * mimic anes Parser interface
//  * move the advancing, parsing, ... stuff out of the `try_read` method
//
#[derive(Debug)]
struct Parser {
    buffer: Vec<u8>,
    internal_events: VecDeque<InternalEvent>,
}

impl Default for Parser {
    fn default() -> Self {
        Parser {
            // This buffer is used for -> 1 <- ANSI escape sequence. Are we
            // aware of any ANSI escape sequence that is bigger? Can we make
            // it smaller?
            //
            // Probably not worth spending more time on this as "there's a plan"
            // to use the anes crate parser.
            buffer: Vec::with_capacity(256),
            // TTY_BUFFER_SIZE is 1_024 bytes. How many ANSI escape sequences can
            // fit? What is an average sequence length? Let's guess here
            // and say that the average ANSI escape sequence length is 8 bytes. Thus
            // the buffer size should be 1024/8=128 to avoid additional allocations
            // when processing large amounts of data.
            //
            // There's no need to make it bigger, because when you look at the `try_read`
            // method implementation, all events are consumed before the next TTY_BUFFER
            // is processed -> events pushed.
            internal_events: VecDeque::with_capacity(128),
        }
    }
}

impl Parser {
    fn advance(&mut self, buffer: &[u8], more: bool) {
        for (idx, byte) in buffer.iter().enumerate() {
            let more = idx + 1 < buffer.len() || more;

            self.buffer.push(*byte);

            match parse_event(&self.buffer, more) {
                Ok(Some(ie)) => {
                    self.internal_events.push_back(ie);
                    self.buffer.clear();
                }
                Ok(None) => {
                    // Event can't be parsed, because we don't have enough bytes for
                    // the current sequence. Keep the buffer and process next bytes.
                }
                Err(_) => {
                    // Event can't be parsed (not enough parameters, parameter is not a number, ...).
                    // Clear the buffer and continue with another sequence.
                    self.buffer.clear();
                }
            }
        }
    }
}

impl Iterator for Parser {
    type Item = InternalEvent;

    fn next(&mut self) -> Option<Self::Item> {
        self.internal_events.pop_front()
    }
}

#[cfg(all(test, not(feature = "event-stream")))]
mod tests {
    use super::*;
    use crate::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::io::Write;
    #[cfg(feature = "libc")]
    use std::os::fd::IntoRawFd;

    #[test]
    fn poll_timeout_rounds_positive_durations_up_to_milliseconds() {
        assert_eq!(round_poll_timeout(None), None);
        assert_eq!(
            round_poll_timeout(Some(Duration::ZERO)),
            Some(Duration::ZERO)
        );
        assert_eq!(
            round_poll_timeout(Some(Duration::from_nanos(1))),
            Some(Duration::from_millis(1))
        );
        assert_eq!(
            round_poll_timeout(Some(Duration::from_millis(3))),
            Some(Duration::from_millis(3))
        );
        assert_eq!(
            round_poll_timeout(Some(Duration::from_millis(3) + Duration::from_nanos(1))),
            Some(Duration::from_millis(4))
        );
    }

    #[test]
    fn poll_timeout_caps_at_the_supported_millisecond_range() {
        #[cfg(target_pointer_width = "32")]
        let max_millis = 1_789_569;
        #[cfg(not(target_pointer_width = "32"))]
        let max_millis = i32::MAX as u64;

        assert_eq!(
            round_poll_timeout(Some(Duration::MAX)),
            Some(Duration::from_millis(max_millis))
        );
    }

    #[test]
    fn zero_timeout_returns_buffered_and_ready_terminal_events() {
        let (tty, mut writer) = UnixStream::pair().unwrap();
        tty.set_nonblocking(true).unwrap();
        #[cfg(feature = "libc")]
        let tty = FileDesc::new(tty.into_raw_fd(), true);
        #[cfg(not(feature = "libc"))]
        let tty = FileDesc::Owned(tty.into());
        let (winch_signal_receiver, _signal_sender) = nonblocking_unix_pair().unwrap();
        let mut source = UnixInternalEventSource {
            parser: Parser::default(),
            tty_buffer: [0; TTY_BUFFER_SIZE],
            tty,
            winch_signal_receiver,
        };

        source.parser.advance(b"a", false);
        writer.write_all(b"b").unwrap();

        let buffered = source.try_read(Some(Duration::ZERO)).unwrap().unwrap();
        assert!(matches!(
            buffered,
            InternalEvent::Event(Event::Key(KeyEvent {
                code: KeyCode::Char('a'),
                modifiers: KeyModifiers::NONE,
                ..
            }))
        ));

        let ready = source.try_read(Some(Duration::ZERO)).unwrap().unwrap();
        assert!(matches!(
            ready,
            InternalEvent::Event(Event::Key(KeyEvent {
                code: KeyCode::Char('b'),
                modifiers: KeyModifiers::NONE,
                ..
            }))
        ));
    }
}

#[cfg(all(test, feature = "libc", not(feature = "event-stream")))]
mod blocking_tty_tests {
    use super::*;
    use crate::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::{fs::File, io::Write, os::fd::FromRawFd, sync::mpsc, thread, time::Instant};

    fn blocking_pty_source() -> (UnixInternalEventSource, File, UnixStream) {
        let mut master = -1;
        let mut slave = -1;
        // SAFETY: both output pointers address valid file descriptor slots;
        // the remaining arguments request the PTY's default size and termios.
        let result = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
            )
        };
        assert_eq!(result, 0, "openpty: {}", io::Error::last_os_error());

        // SAFETY: openpty returned a valid slave descriptor and `attributes`
        // points to initialized writable storage.
        let mut attributes = unsafe { std::mem::zeroed::<libc::termios>() };
        assert_eq!(unsafe { libc::tcgetattr(slave, &mut attributes) }, 0);
        // SAFETY: `attributes` is a valid termios value.
        unsafe { libc::cfmakeraw(&mut attributes) };
        attributes.c_cc[libc::VMIN] = 1;
        attributes.c_cc[libc::VTIME] = 0;
        // SAFETY: `slave` is open and `attributes` contains valid termios state.
        assert_eq!(
            unsafe { libc::tcsetattr(slave, libc::TCSANOW, &attributes) },
            0
        );
        // SAFETY: F_GETFL only reads flags from the open slave descriptor.
        let flags = unsafe { libc::fcntl(slave, libc::F_GETFL) };
        assert!(flags >= 0);
        assert_eq!(flags & libc::O_NONBLOCK, 0);

        // SAFETY: openpty returned distinct valid descriptors; ownership is
        // transferred to File and FileDesc respectively.
        let master = unsafe { File::from_raw_fd(master) };
        let tty = FileDesc::new(slave, true);
        let (winch_signal_receiver, signal_sender) = nonblocking_unix_pair().unwrap();
        let source = UnixInternalEventSource {
            parser: Parser::default(),
            tty_buffer: [0; TTY_BUFFER_SIZE],
            tty,
            winch_signal_receiver,
        };
        (source, master, signal_sender)
    }

    fn spawn_read(
        mut source: UnixInternalEventSource,
        timeout: Duration,
    ) -> (
        mpsc::Receiver<(
            UnixInternalEventSource,
            io::Result<Option<InternalEvent>>,
            Duration,
        )>,
        thread::JoinHandle<()>,
    ) {
        let (sender, receiver) = mpsc::channel();
        let thread = thread::spawn(move || {
            let start = Instant::now();
            let result = source.try_read(Some(timeout));
            let _ = sender.send((source, result, start.elapsed()));
        });
        (receiver, thread)
    }

    #[test]
    fn zero_timeout_does_not_wait_for_a_fragmented_escape_on_blocking_tty() {
        let (source, mut master, _signal_sender) = blocking_pty_source();
        master.write_all(b"\x1b[").unwrap();
        let (receiver, thread) = spawn_read(source, Duration::ZERO);
        let (mut source, result) = match receiver.recv_timeout(Duration::from_secs(5)) {
            Ok((source, result, _elapsed)) => (source, result),
            Err(_) => {
                master.write_all(b"A").unwrap();
                let (_source, result, elapsed) = receiver
                    .recv_timeout(Duration::from_secs(5))
                    .expect("read thread remained blocked after completing the escape");
                thread.join().unwrap();
                panic!("zero-timeout read waited for the escape suffix: {elapsed:?}, {result:?}");
            }
        };
        thread.join().unwrap();
        assert!(result.unwrap().is_none());

        master.write_all(b"A").unwrap();
        let event = source
            .try_read(Some(Duration::from_millis(100)))
            .unwrap()
            .unwrap();
        assert!(matches!(
            event,
            InternalEvent::Event(Event::Key(KeyEvent {
                code: KeyCode::Up,
                modifiers: KeyModifiers::NONE,
                ..
            }))
        ));
    }

    #[test]
    fn zero_timeout_does_not_wait_for_fragmented_utf8_on_blocking_tty() {
        let (source, mut master, _signal_sender) = blocking_pty_source();
        master.write_all(&[0xE2]).unwrap();
        let (receiver, thread) = spawn_read(source, Duration::ZERO);
        let (mut source, result) = match receiver.recv_timeout(Duration::from_secs(5)) {
            Ok((source, result, _elapsed)) => (source, result),
            Err(_) => {
                master.write_all(&[0x82, 0xAC]).unwrap();
                let (_source, result, elapsed) = receiver
                    .recv_timeout(Duration::from_secs(5))
                    .expect("read thread remained blocked after completing UTF-8");
                thread.join().unwrap();
                panic!("zero-timeout read waited for UTF-8 suffix: {elapsed:?}, {result:?}");
            }
        };
        thread.join().unwrap();
        assert!(result.unwrap().is_none());

        master.write_all(&[0x82, 0xAC]).unwrap();
        let event = source
            .try_read(Some(Duration::from_millis(100)))
            .unwrap()
            .unwrap();
        assert!(matches!(
            event,
            InternalEvent::Event(Event::Key(KeyEvent {
                code: KeyCode::Char('€'),
                modifiers: KeyModifiers::NONE,
                ..
            }))
        ));
    }

    #[test]
    fn finite_timeout_does_not_wait_for_fragmented_utf8_on_blocking_tty() {
        let (source, mut master, _signal_sender) = blocking_pty_source();
        master.write_all(&[0xE2]).unwrap();
        let timeout = Duration::from_millis(40);
        let (receiver, thread) = spawn_read(source, timeout);
        let outcome = receiver.recv_timeout(Duration::from_secs(5));
        let (mut source, result, elapsed) = match outcome {
            Ok(outcome) => outcome,
            Err(_) => {
                master.write_all(&[0x82, 0xAC]).unwrap();
                let (_source, result, elapsed) = receiver
                    .recv_timeout(Duration::from_secs(5))
                    .expect("read thread remained blocked after completing UTF-8");
                thread.join().unwrap();
                panic!("finite-timeout read waited for UTF-8 suffix: {elapsed:?}, {result:?}");
            }
        };
        thread.join().unwrap();
        assert!(
            elapsed >= timeout,
            "returned before its deadline: {elapsed:?}"
        );
        assert!(result.unwrap().is_none());

        master.write_all(&[0x82, 0xAC]).unwrap();
        let event = source
            .try_read(Some(Duration::from_millis(100)))
            .unwrap()
            .unwrap();
        assert!(matches!(
            event,
            InternalEvent::Event(Event::Key(KeyEvent {
                code: KeyCode::Char('€'),
                modifiers: KeyModifiers::NONE,
                ..
            }))
        ));
    }
}
