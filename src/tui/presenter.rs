//! The terminal presenter: the only code that writes to the terminal. It
//! splits a prepared frame into rows, diffs them against what the terminal
//! last showed, sanitizes each changed row and emits it inside a
//! synchronized update.

use super::{async_open::spawn_named, external, file_info::InfoRenderCache, search_ui, ScreenSize};
use crossterm::{
    cursor::{Hide, MoveTo},
    event::Event,
    execute, queue,
    style::{Print, ResetColor},
    terminal::{self, Clear, ClearType},
};
use std::{
    io::{self, Write},
    process::{Command, Stdio},
};

pub(super) fn pointer_shape_sequence(hand: bool, tmux: bool) -> &'static str {
    match (hand, tmux) {
        (true, true) => "\x1bPtmux;\x1b\x1b]22;pointer\x1b\x1b\\\x1b\\",
        (false, true) => "\x1bPtmux;\x1b\x1b]22;\x1b\x1b\\\x1b\\",
        (true, false) => "\x1b]22;pointer\x1b\\",
        (false, false) => "\x1b]22;\x1b\\",
    }
}

pub(super) struct TerminalGuard;

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = external::leave_terminal(&mut io::stdout());
    }
}

pub(super) fn frame_move(frame: &[u8], start: usize) -> Option<(usize, usize)> {
    if !frame.get(start..)?.starts_with(b"\x1b[") {
        return None;
    }
    let mut index = start + 2;
    let mut row = 0usize;
    let mut digits = 0;
    while let Some(byte @ b'0'..=b'9') = frame.get(index).copied() {
        row = row.checked_mul(10)?.checked_add((byte - b'0') as usize)?;
        index += 1;
        digits += 1;
    }
    if digits == 0 || frame.get(index) != Some(&b';') {
        return None;
    }
    index += 1;
    if frame.get(index..index + 2) != Some(&b"1H"[..]) {
        return None;
    }
    (row > 0).then_some((index + 2, row - 1))
}

pub(super) fn split_frame_rows(frame: &[u8], rows: &mut Vec<Vec<u8>>, height: usize) {
    rows.resize_with(height, Vec::new);
    rows.truncate(height);
    for row in rows.iter_mut() {
        row.clear();
    }
    let mut current: Option<usize> = None;
    let mut segment = 0;
    let mut index = 0;
    while index < frame.len() {
        if let Some((next, row)) = frame_move(frame, index) {
            if let Some(current) = current {
                rows[current].extend_from_slice(&frame[segment..index]);
            }
            current = (row < height).then_some(row);
            segment = next;
            index = next;
        } else {
            index += 1;
        }
    }
    if let Some(current) = current {
        rows[current].extend_from_slice(&frame[segment..]);
    }
}

#[derive(Default)]
pub(super) struct ScreenPresenter {
    pub(super) front: Vec<Vec<u8>>,
    /// Whether each front row passed the output backstop unchanged, so an
    /// unchanged fixed row can be repainted without scanning it again.
    front_clean: Vec<bool>,
    back: Vec<Vec<u8>>,
    initialized: bool,
    width: usize,
    last_info_frame: Option<(u64, usize, usize)>,
    echo_text: String,
    echo_row: String,
    echo_width: usize,
    pointer_hand: bool,
}

impl ScreenPresenter {
    pub(super) fn invalidate(&mut self) {
        self.initialized = false;
        self.last_info_frame = None;
    }

    /// Forget everything the terminal showed, after another program had it.
    fn forget_terminal(&mut self) {
        self.invalidate();
        self.pointer_hand = false;
    }

    pub(super) fn set_pointer_shape(
        &mut self,
        output: &mut impl Write,
        hand: bool,
    ) -> io::Result<()> {
        if self.pointer_hand != hand {
            self.pointer_hand = hand;
            execute!(
                output,
                Print(pointer_shape_sequence(
                    hand,
                    std::env::var_os("TMUX").is_some()
                ))
            )?;
        }
        Ok(())
    }

    fn prepare_echo(&mut self, text: &str, width: usize) {
        if self.echo_text != text || self.echo_width != width {
            self.echo_text.clear();
            self.echo_text.push_str(text);
            search_ui::prompt_into(&mut self.echo_row, text, width);
            self.echo_width = width;
        }
    }

    pub(super) fn present(
        &mut self,
        output: &mut impl Write,
        frame: &[u8],
        layout: FrameLayout,
        which_key: Option<&str>,
        echo: Option<&str>,
    ) -> io::Result<()> {
        let FrameLayout {
            width,
            height,
            header_rows,
            modeline_row,
        } = layout;
        self.last_info_frame = None;
        split_frame_rows(frame, &mut self.back, height);
        if height > 0 {
            self.prepare_echo(which_key.or(echo).unwrap_or(""), width);
            self.back[height - 1].clear();
            self.back[height - 1].extend_from_slice(self.echo_row.as_bytes());
        }
        paint_prepared_rows(
            output,
            &mut self.front,
            &mut self.front_clean,
            &mut self.initialized,
            &mut self.width,
            RowPaintOptions {
                width,
                height,
                header_rows,
                modeline_row,
                refresh_body: true,
            },
            |index| &self.back[index],
        )
    }

    pub(super) fn present_info(
        &mut self,
        output: &mut impl Write,
        cache: &InfoRenderCache,
        echo: Option<&str>,
    ) -> io::Result<()> {
        let width = cache.width();
        let height = cache.height();
        self.prepare_echo(echo.unwrap_or(""), width);
        let key = (cache.epoch(), width, height);
        let refresh_body = self.last_info_frame != Some(key);
        paint_prepared_rows(
            output,
            &mut self.front,
            &mut self.front_clean,
            &mut self.initialized,
            &mut self.width,
            RowPaintOptions {
                width,
                height,
                header_rows: 1,
                modeline_row: height.saturating_sub(2),
                refresh_body,
            },
            |index| {
                if index == height.saturating_sub(1) {
                    self.echo_row.as_bytes()
                } else {
                    cache.row(index)
                }
            },
        )?;
        self.last_info_frame = Some(key);
        Ok(())
    }
}

/// Take the screen back after the terminal was released: repaint every row,
/// and queue a resize when the terminal changed size in the meantime.
pub(super) fn resume_screen(
    presenter: &mut ScreenPresenter,
    screen: ScreenSize,
    deferred_event: &mut Option<Event>,
) {
    presenter.forget_terminal();
    if deferred_event.is_some() {
        return;
    }
    if let Ok((width, height)) = terminal::size() {
        if (width as usize, height as usize) != (screen.width, screen.height) {
            *deferred_event = Some(Event::Resize(width, height));
        }
    }
}

pub(super) fn refresh_tmux_clients() {
    // A resumed client may have lost its own display while tmux still holds
    // the complete pane. Repainting the pane alone may not refresh that client.
    if std::env::var_os("TMUX").is_none() {
        return;
    }
    let Some(pane) = std::env::var_os("TMUX_PANE") else {
        return;
    };
    spawn_named("ov-tmux-refresh", move || {
        let Ok(clients) = Command::new("tmux")
            .arg("list-clients")
            .arg("-t")
            .arg(pane)
            .arg("-F")
            .arg("#{client_tty}")
            .output()
        else {
            return;
        };
        if !clients.status.success() {
            return;
        }
        for tty in String::from_utf8_lossy(&clients.stdout).lines() {
            if tty.is_empty() {
                continue;
            }
            let _ = Command::new("tmux")
                .arg("refresh-client")
                .arg("-t")
                .arg(tty)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    });
}

#[derive(Clone, Copy)]
pub(super) struct FrameLayout {
    width: usize,
    height: usize,
    header_rows: usize,
    modeline_row: usize,
}

impl FrameLayout {
    pub(super) const fn new(
        width: usize,
        height: usize,
        header_rows: usize,
        modeline_row: usize,
    ) -> Self {
        Self {
            width,
            height,
            header_rows,
            modeline_row,
        }
    }
}

struct RowPaintOptions {
    width: usize,
    height: usize,
    header_rows: usize,
    modeline_row: usize,
    refresh_body: bool,
}

fn paint_prepared_rows<'a>(
    output: &mut impl Write,
    front: &mut Vec<Vec<u8>>,
    front_clean: &mut Vec<bool>,
    initialized: &mut bool,
    stored_width: &mut usize,
    options: RowPaintOptions,
    row_at: impl Fn(usize) -> &'a [u8],
) -> io::Result<()> {
    let RowPaintOptions {
        width,
        height,
        header_rows,
        modeline_row,
        refresh_body,
    } = options;
    let first = !*initialized;
    let full = first || front.len() != height || *stored_width != width;
    front.resize_with(height, Vec::new);
    front.truncate(height);
    front_clean.resize(height, false);
    front_clean.truncate(height);
    output.write_all(b"\x1b[?2026h")?;
    if first {
        queue!(output, Clear(ClearType::All), Hide)?;
    }
    for (index, (front_row, clean)) in front
        .iter_mut()
        .zip(front_clean.iter_mut())
        .enumerate()
        .take(height)
    {
        let fixed =
            index < header_rows || index == modeline_row || index == height.saturating_sub(1);
        if !ov_render::legacy::inspect_row(full, refresh_body, fixed) {
            continue;
        }
        let row = row_at(index);
        let changed = front_row != row;
        if !ov_render::legacy::emit_row(full, fixed, changed) {
            continue;
        }
        queue!(output, MoveTo(0, index as u16), ResetColor)?;
        // Backstop: a row only reaches the terminal with the escape sequences
        // the program generates. Only rows whose bytes changed, or that failed
        // the check before, are scanned.
        if changed || !*clean {
            let safe = crate::input_safety::sanitize_row(row);
            *clean = matches!(safe, std::borrow::Cow::Borrowed(_));
            output.write_all(&safe)?;
        } else {
            output.write_all(row)?;
        }
        if !fixed {
            queue!(output, ResetColor, Clear(ClearType::UntilNewLine))?;
        }
        if changed {
            front_row.clear();
            front_row.extend_from_slice(row);
        }
    }
    output.write_all(b"\x1b[?2026l")?;
    output.flush()?;
    *initialized = true;
    *stored_width = width;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retained_header_and_footer_are_repainted_without_clearing() {
        let mut presenter = ScreenPresenter::default();
        let frame = b"\x1b[1;1Hheader\x1b[2;1Hbody\x1b[3;1Hfooter";
        let mut output = Vec::new();
        presenter
            .present(
                &mut output,
                frame,
                FrameLayout::new(10, 4, 1, 2),
                None,
                None,
            )
            .unwrap();
        assert!(output.windows(4).any(|part| part == b"\x1b[2J"));
        output.clear();
        presenter
            .present(
                &mut output,
                frame,
                FrameLayout::new(10, 4, 1, 2),
                None,
                None,
            )
            .unwrap();
        assert!(!output.windows(4).any(|part| part == b"\x1b[2J"));
        assert!(output.windows(6).any(|part| part == b"header"));
        assert!(output.windows(6).any(|part| part == b"footer"));
        assert!(!output.windows(4).any(|part| part == b"body"));
        let mut rows = Vec::new();
        split_frame_rows(frame, &mut rows, 4);
        assert_eq!(rows[0], b"header");
        assert_eq!(rows[1], b"body");
        assert_eq!(rows[2], b"footer");
        output.clear();
        presenter
            .present(
                &mut output,
                frame,
                FrameLayout::new(11, 4, 1, 2),
                None,
                None,
            )
            .unwrap();
        assert!(!output.windows(4).any(|part| part == b"\x1b[2J"));
        assert!(output.windows(6).any(|part| part == b"header"));
        assert!(output.windows(6).any(|part| part == b"footer"));
    }

    #[test]
    fn presenter_backstop_drops_escapes_the_program_did_not_generate() {
        let mut presenter = ScreenPresenter::default();
        let frame =
            b"\x1b[1;1Hevil\x1b]2;PWNED\x07name\x1b[2;1H\x1b[31mbody\x1b[6n\x1b[0m\x1b[3;1Hmodeline\xc2\x9b2J";
        let layout = FrameLayout::new(40, 4, 1, 2);
        for _ in 0..2 {
            // The second frame repaints the unchanged fixed rows; they must
            // stay sanitized.
            let mut output = Vec::new();
            presenter
                .present(&mut output, frame, layout, None, None)
                .unwrap();
            assert!(!output.windows(2).any(|part| part == b"\x1b]"));
            assert!(!output.contains(&0x07));
            assert!(!output.windows(2).any(|part| part == b"\xc2\x9b"));
            assert!(!output.windows(4).any(|part| part == b"\x1b[6n"));
            assert!(output.windows(4).any(|part| part == b"name"));
            assert!(output.windows(11).any(|part| part == b"modeline2J\x1b"));
        }
        let mut output = Vec::new();
        presenter
            .present(&mut output, frame, layout, None, None)
            .unwrap();
        assert!(!output.windows(4).any(|part| part == b"body"));
        presenter.invalidate();
        output.clear();
        presenter
            .present(&mut output, frame, layout, None, None)
            .unwrap();
        assert!(output
            .windows(13)
            .any(|part| part == b"\x1b[31mbody\x1b[0m"));
    }

    #[test]
    fn invalidating_presenter_repaints_unchanged_body_after_terminal_reset() {
        let mut presenter = ScreenPresenter::default();
        let frame = b"\x1b[1;1Hheader\x1b[2;1Hbody\x1b[3;1Hmodeline";
        let layout = FrameLayout::new(20, 4, 1, 2);
        presenter
            .present(&mut Vec::new(), frame, layout, None, None)
            .unwrap();
        let mut output = Vec::new();
        presenter
            .present(&mut output, frame, layout, None, None)
            .unwrap();
        assert!(!output.windows(4).any(|part| part == b"body"));

        presenter.invalidate();
        output.clear();
        presenter
            .present(&mut output, frame, layout, None, None)
            .unwrap();
        assert!(output.windows(4).any(|part| part == b"\x1b[2J"));
        assert!(output.windows(4).any(|part| part == b"body"));
    }

    #[test]
    fn terminal_pointer_hint_changes_only_with_hover_state() {
        let mut presenter = ScreenPresenter::default();
        let mut output = Vec::new();
        presenter.set_pointer_shape(&mut output, true).unwrap();
        presenter.set_pointer_shape(&mut output, true).unwrap();
        presenter.set_pointer_shape(&mut output, false).unwrap();
        let tmux = std::env::var_os("TMUX").is_some();
        assert_eq!(
            output,
            format!(
                "{}{}",
                pointer_shape_sequence(true, tmux),
                pointer_shape_sequence(false, tmux)
            )
            .as_bytes()
        );
        assert_eq!(
            pointer_shape_sequence(true, true),
            "\x1bPtmux;\x1b\x1b]22;pointer\x1b\x1b\\\x1b\\"
        );
    }
}
