use std::{
    io::{self, Error, ErrorKind, Write},
    time::{Duration, Instant},
};

use crate::{
    event::{filter::CursorPositionFilter, poll_internal, read_internal, InternalEvent},
    terminal::{disable_raw_mode, enable_raw_mode, sys::is_raw_mode_enabled},
};

/// Returns the cursor position (column, row).
///
/// The top left cell is represented as `(0, 0)`.
///
/// On unix systems, this function will block and possibly time out while
/// [`crossterm::event::read`](crate::event::read) or [`crossterm::event::poll`](crate::event::poll) are being called.
pub fn position() -> io::Result<(u16, u16)> {
    position_with_timeout(&mut io::stdout(), Duration::from_secs(2))
}

/// Returns the cursor position (column, row), waiting no longer than `timeout`.
///
/// The cursor query is written to `output`. Events decoded while waiting that
/// are not cursor-position responses remain available to the event reader.
pub fn position_with_timeout(
    output: &mut impl Write,
    timeout: Duration,
) -> io::Result<(u16, u16)> {
    let started = Instant::now();
    let restore_raw_mode = !is_raw_mode_enabled();
    if restore_raw_mode {
        enable_raw_mode()?;
    }
    let result = read_position_raw(output, started, timeout);
    if restore_raw_mode {
        disable_raw_mode()?;
    }
    result
}

fn read_position_raw(
    output: &mut impl Write,
    started: Instant,
    timeout: Duration,
) -> io::Result<(u16, u16)> {
    // Use `ESC [ 6 n` to query the cursor position.
    output.write_all(b"\x1B[6n")?;
    output.flush()?;

    loop {
        let remaining = timeout.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Err(cursor_position_timeout());
        }
        match poll_internal(Some(remaining), &CursorPositionFilter) {
            Ok(true) => match read_internal(&CursorPositionFilter) {
                Ok(InternalEvent::CursorPosition(x, y)) => {
                    if started.elapsed() <= timeout {
                        return Ok((x, y));
                    }
                    return Err(cursor_position_timeout());
                }
                Ok(_) => continue,
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            },
            Ok(false) => return Err(cursor_position_timeout()),
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
}

fn cursor_position_timeout() -> Error {
    Error::new(
        ErrorKind::TimedOut,
        "The cursor position could not be read before the deadline",
    )
}
