//! WASIX input transport with the same ANSI decoder as Unix terminals.
use std::{
    fs::File,
    io::{self, Read},
    os::fd::{AsRawFd, FromRawFd},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, OnceLock,
    },
    time::Duration,
};

use crate::event::{
    source::{parser::Parser, EventSource},
    timeout::PollTimeout,
    Event, InternalEvent,
};

// The input reader and worker publishers share one process-lifetime eventfd.
// It is independent of the reader lock, so a worker can wake blocking poll.
static WAKE_FD: OnceLock<Result<File, String>> = OnceLock::new();

fn wake_fd() -> io::Result<&'static File> {
    WAKE_FD
        .get_or_init(|| {
            // SAFETY: the runtime returns a new owned event descriptor on success.
            let fd = unsafe { wasix::fd_event(0, 0) }.map_err(|error| error.to_string())?;
            // SAFETY: this call uniquely transfers ownership of the newly created fd.
            let file = unsafe { File::from_raw_fd(fd as libc::c_int) };
            // SAFETY: the descriptor is live; fcntl does not access user memory.
            if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } < 0 {
                return Err(io::Error::last_os_error().to_string());
            }
            Ok(file)
        })
        .as_ref()
        .map_err(|error| io::Error::other(error.clone()))
}

/// Publish a coalescible wake without waiting for the input reader's lock.
pub(crate) fn wake() -> io::Result<()> {
    let fd = wake_fd()?.as_raw_fd();
    let value = 1u64;
    loop {
        // SAFETY: eventfd consumes one initialized eight-byte counter value.
        let written = unsafe { libc::write(fd, (&value as *const u64).cast(), 8) };
        if written == 8 {
            return Ok(());
        }
        if written >= 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "short event notification",
            ));
        }
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        // A saturated nonblocking counter already proves a pending wake.
        if error.kind() == io::ErrorKind::WouldBlock {
            return Ok(());
        }
        return Err(error);
    }
}

pub(crate) struct WasixEventSource {
    parser: Parser,
    buffer: [u8; 1024],
    resized: Arc<AtomicBool>,
    handler: signal_hook::SigId,
}

impl WasixEventSource {
    pub(crate) fn new(escape_window: std::time::Duration) -> io::Result<Self> {
        wake_fd()?;
        let resized = Arc::new(AtomicBool::new(false));
        let handler = signal_hook::flag::register(libc::SIGWINCH, Arc::clone(&resized))?;
        Ok(Self {
            parser: Parser::with_escape_window(escape_window),
            buffer: [0; 1024],
            resized,
            handler,
        })
    }

    fn decoded(&mut self) -> io::Result<Option<InternalEvent>> {
        let event = self.parser.next();
        if let Some(InternalEvent::Event(Event::Resize(cols, rows))) = event {
            crate::terminal::sys::adopt_size(cols, rows)?;
        }
        Ok(event)
    }

    fn resize(&self) -> io::Result<Option<InternalEvent>> {
        if self.resized.swap(false, Ordering::AcqRel) {
            let (cols, rows) = crate::terminal::size()?;
            return Ok(Some(InternalEvent::Event(Event::Resize(cols, rows))));
        }
        Ok(None)
    }
}

impl Drop for WasixEventSource {
    fn drop(&mut self) {
        signal_hook::low_level::unregister(self.handler);
    }
}

impl EventSource for WasixEventSource {
    fn try_read(&mut self, timeout: Option<Duration>) -> io::Result<Option<InternalEvent>> {
        let timeout = PollTimeout::new(timeout);
        loop {
            if let Some(event) = self.decoded()? {
                return Ok(Some(event));
            }
            if let Some(event) = self.resize()? {
                return Ok(Some(event));
            }
            let mut fds = [
                libc::pollfd {
                    fd: 0,
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: wake_fd()?.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            let millis = timeout.leftover().map_or(-1, |duration| {
                duration
                    .as_millis()
                    .saturating_add(u128::from(duration.subsec_nanos() % 1_000_000 != 0))
                    .min(i32::MAX as u128) as i32
            });
            // SAFETY: both elements are live file descriptors in a valid array.
            let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, millis) };
            if fds[1].revents & libc::POLLIN != 0 {
                let mut count = 0u64;
                let read = loop {
                    // SAFETY: a ready eventfd writes one eight-byte counter value.
                    let read = unsafe { libc::read(fds[1].fd, (&mut count as *mut u64).cast(), 8) };
                    if read >= 0 {
                        break read;
                    }
                    let error = io::Error::last_os_error();
                    if error.kind() != io::ErrorKind::Interrupted {
                        return Err(error);
                    }
                };
                if read != 8 {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "short event notification",
                    ));
                }
                let (cols, rows) = crate::terminal::size()?;
                return Ok(Some(InternalEvent::Event(Event::Resize(cols, rows))));
            }
            if fds[1].revents != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "wake notification closed",
                ));
            }
            if let Some(event) = self.resize()? {
                return Ok(Some(event));
            }
            if ready < 0 {
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::Interrupted {
                    return Err(error);
                }
            } else if ready == 0 {
                return Ok(None);
            } else if fds[0].revents & libc::POLLIN != 0 {
                match io::stdin().read(&mut self.buffer) {
                    Ok(0) => {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "terminal closed",
                        ))
                    }
                    Ok(count) => self
                        .parser
                        .advance(&self.buffer[..count], count == self.buffer.len()),
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(error) => return Err(error),
                }
            } else if fds[0].revents != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "terminal poll failed",
                ));
            }
            // Return decoded data even for a zero-duration readiness probe.
            if let Some(event) = self.decoded()? {
                return Ok(Some(event));
            }
            if timeout.elapsed() {
                return Ok(None);
            }
        }
    }
}
