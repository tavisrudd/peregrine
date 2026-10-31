//! Borrowed, stack-backed descriptor polling at the native platform boundary.
use std::io;
use std::os::fd::{AsRawFd, BorrowedFd};

pub(crate) struct Slot<'a> {
    fd: Option<BorrowedFd<'a>>,
    pub(crate) events: libc::c_short,
    pub(crate) revents: libc::c_short,
}

impl<'a> Slot<'a> {
    pub(crate) fn new(fd: Option<BorrowedFd<'a>>, events: libc::c_short) -> Self {
        Self {
            fd,
            events,
            revents: 0,
        }
    }
}

/// Poll once, leaving timeout conversion and interruption policy to the caller.
pub(crate) fn poll<const N: usize>(slots: &mut [Slot<'_>; N], timeout: i32) -> io::Result<usize> {
    let mut raw: [libc::pollfd; N] = std::array::from_fn(|i| libc::pollfd {
        fd: slots[i].fd.map_or(-1, |fd| fd.as_raw_fd()),
        events: slots[i].events,
        revents: 0,
    });
    // SAFETY: the array is initialized and writable, and each enabled descriptor
    // remains borrowed for the synchronous call. Negative descriptors are ignored.
    let result = unsafe { libc::poll(raw.as_mut_ptr(), N as libc::nfds_t, timeout) };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    for (slot, fd) in slots.iter_mut().zip(raw) {
        slot.revents = fd.revents;
    }
    Ok(result as usize)
}

#[cfg(test)]
mod tests;
