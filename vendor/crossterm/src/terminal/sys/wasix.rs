//! WASIX process TTY state; ANSI presentation remains shared with other terminals.
use std::{io, mem::MaybeUninit};

use parking_lot::Mutex;

use crate::terminal::WindowSize;

struct SavedMode {
    attributes: libc::termios,
    terminal: wasix::Tty,
}

static SAVED_MODE: Mutex<Option<SavedMode>> = parking_lot::const_mutex(None);

fn tty_state() -> io::Result<wasix::Tty> {
    let mut state = MaybeUninit::uninit();
    // SAFETY: tty_get initializes the complete record on success.
    unsafe {
        wasix::tty_get(state.as_mut_ptr()).map_err(|error| io::Error::other(error.to_string()))?;
        Ok(state.assume_init())
    }
}

fn set_tty(state: &mut wasix::Tty) -> io::Result<()> {
    // SAFETY: state is an initialized, writable TTY record.
    unsafe { wasix::tty_set(state).map_err(|error| io::Error::other(error.to_string())) }
}

pub(crate) fn is_raw_mode_enabled() -> bool {
    SAVED_MODE.lock().is_some()
}

pub(crate) fn enable_raw_mode() -> io::Result<()> {
    let mut prior = SAVED_MODE.lock();
    if prior.is_some() {
        return Ok(());
    }
    let terminal = tty_state()?;
    let mut attributes = MaybeUninit::<libc::termios>::uninit();
    // SAFETY: fd 0 is the runtime's attached terminal and the output is valid.
    if unsafe { libc::tcgetattr(0, attributes.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: tcgetattr succeeded and initialized attributes.
    let attributes = unsafe { attributes.assume_init() };
    let mut raw = attributes;
    // WASIX termios represents canonical buffering and echo; the TTY extension
    // additionally controls line-feed processing. It has no Unix ISIG driver.
    raw.c_lflag &= !(libc::ICANON | libc::ECHO);
    raw.c_cc[libc::VMIN] = 1;
    raw.c_cc[libc::VTIME] = 0;
    // SAFETY: raw is initialized and lives through the call.
    if unsafe { libc::tcsetattr(0, libc::TCSANOW, &raw) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let mut state = terminal;
    state.echo = wasix::BOOL_FALSE;
    state.line_buffered = wasix::BOOL_FALSE;
    state.line_feeds = wasix::BOOL_FALSE;
    if let Err(error) = set_tty(&mut state) {
        // SAFETY: restore the initialized attributes after partial failure.
        unsafe { libc::tcsetattr(0, libc::TCSANOW, &attributes) };
        return Err(error);
    }
    *prior = Some(SavedMode {
        attributes,
        terminal,
    });
    Ok(())
}

pub(crate) fn disable_raw_mode() -> io::Result<()> {
    let mut prior = SAVED_MODE.lock();
    if let Some(saved) = prior.as_ref() {
        // Preserve current dimensions and TTY attachment when restoring modes.
        let mut state = tty_state()?;
        state.echo = saved.terminal.echo;
        state.line_buffered = saved.terminal.line_buffered;
        state.line_feeds = saved.terminal.line_feeds;
        // SAFETY: saved attributes were initialized by tcgetattr.
        if unsafe { libc::tcsetattr(0, libc::TCSANOW, &saved.attributes) } != 0 {
            return Err(io::Error::last_os_error());
        }
        set_tty(&mut state)?;
        *prior = None;
    }
    Ok(())
}

pub(crate) fn size() -> io::Result<(u16, u16)> {
    let size = window_size()?;
    Ok((size.columns, size.rows))
}

pub(crate) fn window_size() -> io::Result<WindowSize> {
    let state = tty_state()?;
    if state.cols == 0 || state.rows == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "terminal has no size",
        ));
    }
    Ok(WindowSize {
        columns: state.cols.min(u16::MAX.into()) as u16,
        rows: state.rows.min(u16::MAX.into()) as u16,
        width: state.width.min(u16::MAX.into()) as u16,
        height: state.height.min(u16::MAX.into()) as u16,
    })
}

/// Adopt dimensions delivered by the terminal transport without a host signal.
pub(crate) fn adopt_size(cols: u16, rows: u16) -> io::Result<()> {
    let mut state = tty_state()?;
    state.cols = cols.into();
    state.rows = rows.into();
    set_tty(&mut state)
}
