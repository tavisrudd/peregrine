//! The confirmation window of `core/confirm-mode`: every yes-or-no question
//! the viewer asks before acting outside itself, such as opening a web link
//! in the browser. It is a small frame-level window drawn over the window,
//! held by the frame's [`Overlay`](super::overlay::Overlay) like the
//! minibuffer's menus. It shows the question, the whole target (sanitized
//! and wrapped, never cut short while it fits the frame), two clickable
//! buttons and a countdown: with no answer after [`TIMEOUT`] it answers No.
//!
//! Keys reach it through the keymap: `core/confirm-mode`'s map binds
//! `core/confirm-yes` and `core/confirm-no`, and it shadows every map below
//! it, so a key it does not bind does nothing while it is open. A click on a
//! button runs the button's command; pointer motion, button releases, the
//! wheel and clicks elsewhere leave it open.
//!
//! The countdown is a deadline, not a wait: the event loop asks [`due`] when
//! to wake and calls [`tick`] with the time; both take the time as an
//! argument, so tests drive them with made-up instants.
//!
//! [`due`]: Confirmation::due
//! [`tick`]: Confirmation::tick

use super::{
    ScreenSize,
    canvas::{Canvas, Patch},
    keymap::Command,
};

use crate::faces::{self, FaceSpec};
use crossterm::event::{Event, KeyEvent, MouseButton, MouseEventKind};
use pere_text::sanitize_label;
use std::{
    ops::Range,
    time::{Duration, Instant},
};
use unicode_width::UnicodeWidthChar;

/// A question left unanswered this long answers No.
pub(super) const TIMEOUT: Duration = Duration::from_secs(5);

/// The widest the window grows on a wide terminal.
use super::window::{ModalLayout as Layout, ModalRequest, ResponsivePolicy};

/// Blank cells the window's rows are filled from.
const BLANK: &str =
    "                                                                                ";

/// What a Yes does. Every yes-or-no question is one of these, and only the
/// event loop carries it out (`settle_confirmation` in `tui.rs`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum ConfirmAction {
    /// Open a web link with the URL opener.
    OpenUrl(String),
}

impl ConfirmAction {
    /// The question, as the window's title.
    pub(super) fn question(&self) -> &'static str {
        match self {
            Self::OpenUrl(_) => "Open link in browser?",
        }
    }

    /// What the question is about, as given (not yet sanitized).
    pub(super) fn target(&self) -> &str {
        match self {
            Self::OpenUrl(url) => url,
        }
    }

    /// The Yes button's label.
    fn yes_label(&self) -> &'static str {
        match self {
            Self::OpenUrl(_) => "[y] Open",
        }
    }
}

/// How a confirmation ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Answer {
    Yes,
    No,
    /// No answer within [`TIMEOUT`]: the same as No.
    TimedOut,
}

impl Answer {
    /// The answer a `core/confirm-mode` command gives.
    fn of(command: Command) -> Option<Self> {
        match command {
            Command::ConfirmYes => Some(Self::Yes),
            Command::ConfirmNo => Some(Self::No),
            _ => None,
        }
    }
}

/// What an input does to an open confirmation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Response {
    /// The input answered it; close it and act on the answer.
    Answer(Answer),
    /// The input is spent on the window and nothing else sees it.
    Keep,
    /// A resize or a focus change: the frame handles it as usual and the
    /// window stays.
    PassThrough,
}

/// What the countdown did at a tick.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Tick {
    Unchanged,
    /// The seconds shown went down: draw again.
    Changed,
    /// The deadline passed: answer No.
    Expired,
}

/// A button as last drawn: its row, its columns and its command.
#[derive(Clone, Debug)]
struct ButtonHit {
    row: usize,
    columns: Range<usize>,
    command: Command,
}

/// An open yes-or-no question.
pub(super) struct Confirmation {
    action: ConfirmAction,
    /// The target made safe to show: controls and bidi controls replaced.
    shown_target: String,
    deadline: Instant,
    /// The whole seconds left as shown, counted down by [`Confirmation::tick`].
    seconds_left: u64,
    /// `seconds_left` as the countdown text, remade only when it changes.
    countdown: String,
    /// The target's lines when wrapped at `wrapped_width` columns, as byte
    /// ranges of `shown_target`; remade only when the width changes.
    wrapped: Vec<Range<usize>>,
    wrapped_width: usize,
    /// Where the last draw put the buttons, for clicks.
    buttons: Vec<ButtonHit>,
}

impl Confirmation {
    pub(super) fn new(action: ConfirmAction, now: Instant) -> Self {
        let shown_target = sanitize_label(action.target()).into_owned();
        let seconds_left = TIMEOUT.as_secs();
        Self {
            action,
            shown_target,
            deadline: now + TIMEOUT,
            seconds_left,
            countdown: countdown_text(seconds_left),
            wrapped: Vec::new(),
            wrapped_width: 0,
            buttons: Vec::with_capacity(2),
        }
    }

    #[cfg(test)]
    pub(super) fn action(&self) -> &ConfirmAction {
        &self.action
    }

    pub(super) fn into_action(self) -> ConfirmAction {
        self.action
    }

    /// The target as the window shows it.
    pub(super) fn shown_target(&self) -> &str {
        &self.shown_target
    }

    /// When the loop must wake for this window next: when the seconds shown
    /// go down, the last time at the deadline.
    pub(super) fn due(&self) -> Instant {
        let later = Duration::from_secs(self.seconds_left.saturating_sub(1));
        self.deadline.checked_sub(later).unwrap_or(self.deadline)
    }

    /// Advance the countdown to `now`.
    pub(super) fn tick(&mut self, now: Instant) -> Tick {
        let remaining = self.deadline.saturating_duration_since(now);
        if remaining.is_zero() {
            return Tick::Expired;
        }
        let seconds = remaining.as_millis().div_ceil(1000) as u64;
        if seconds == self.seconds_left {
            return Tick::Unchanged;
        }
        self.seconds_left = seconds;
        self.countdown = countdown_text(seconds);
        Tick::Changed
    }

    /// What `input` does to the window. A key goes through `resolve`, the
    /// keymap with `core/confirm-mode` active; a left click on a button runs
    /// the button's command.
    pub(super) fn respond(
        &self,
        input: &Event,
        resolve: impl FnOnce(KeyEvent) -> Option<Command>,
    ) -> Response {
        let command = match input {
            Event::Key(key) => resolve(*key),
            Event::Mouse(mouse) if mouse.kind == MouseEventKind::Down(MouseButton::Left) => {
                self.button_at(mouse.column as usize, mouse.row as usize)
            }
            Event::Resize(..) | Event::FocusGained | Event::FocusLost => {
                return Response::PassThrough;
            }
            _ => None,
        };
        command
            .and_then(Answer::of)
            .map_or(Response::Keep, Response::Answer)
    }

    /// The command of the button drawn at `column`, `row`.
    fn button_at(&self, column: usize, row: usize) -> Option<Command> {
        self.buttons
            .iter()
            .find(|button| button.row == row && button.columns.contains(&column))
            .map(|button| button.command)
    }

    fn wrap(&mut self, width: usize) {
        if self.wrapped_width == width && !self.wrapped.is_empty() {
            return;
        }
        self.wrapped_width = width;
        self.wrapped.clear();
        let mut start = 0;
        let mut columns = 0;
        for (at, ch) in self.shown_target.char_indices() {
            let cells = ch.width().unwrap_or(0);
            if columns + cells > width && at > start {
                self.wrapped.push(start..at);
                start = at;
                columns = 0;
            }
            columns += cells;
        }
        if start < self.shown_target.len() || self.wrapped.is_empty() {
            self.wrapped.push(start..self.shown_target.len());
        }
    }

    /// Where the window goes on `screen`, with the target wrapped to fit.
    fn layout(&mut self, screen: ScreenSize) -> Option<Layout> {
        let space = ResponsivePolicy::modal_space(ModalRequest {
            columns: screen.width,
            rows: screen.height,
            yes_bytes: self.action.yes_label().len(),
            no_bytes: NO.len(),
        })?;
        // Resolve feasibility before mutating the local wrap cache.
        self.wrap(space.inner);
        Some(ResponsivePolicy::modal_layout(space, self.wrapped.len()))
    }

    /// Draw the window centred over the frame's rows above the echo area.
    /// On a frame too small for it, one row at the top asks the question.
    pub(super) fn draw(&mut self, canvas: &mut Canvas, screen: ScreenSize) {
        self.buttons.clear();
        let Some(layout) = self.layout(screen) else {
            self.draw_compact(canvas, screen.width);
            return;
        };
        let Layout {
            top,
            left,
            outer,
            inner,
            target_rows,
            blank,
            buttons_row,
            box_rows,
        } = layout;
        let bottom = top + box_rows - 1;
        for row in top..=bottom {
            fill(canvas, row, left, outer);
        }
        super::window::draw_box_border(
            canvas,
            super::canvas::Rect {
                x: left,
                y: top,
                width: outer,
                height: box_rows,
            },
            &faces::CONFIRM_BORDER,
        );
        // The question as the top border's title.
        let title_room = outer.saturating_sub(4);
        let end = write(canvas, top, left + 1, " ", 1, &faces::CONFIRM_WINDOW);
        let end = write(
            canvas,
            top,
            end,
            self.action.question(),
            title_room,
            &faces::SEARCH_PROMPT,
        );
        write(canvas, top, end, " ", 1, &faces::CONFIRM_WINDOW);
        // The target, wrapped. If the frame is too short for all of it, the
        // last row shown ends with an ellipsis.
        let cut = target_rows < self.wrapped.len();
        for index in 0..target_rows {
            let row = top + 1 + index;
            let range = self.wrapped[index].clone();
            if cut && index + 1 == target_rows {
                let end = canvas.text_mapped_elided(
                    row,
                    left + 2,
                    &self.shown_target[range.start..],
                    inner,
                );
                style(canvas, row, left + 2, end, &faces::CONFIRM_TARGET);
            } else {
                let text = &self.shown_target[range];
                write(canvas, row, left + 2, text, inner, &faces::CONFIRM_TARGET);
            }
        }
        // The buttons: side by side and centred when they fit, else stacked.
        let first = top + 1 + target_rows + usize::from(blank);
        let yes = self.action.yes_label();
        if buttons_row {
            let x = ResponsivePolicy::modal_button_column(left, inner, yes.len(), NO.len());
            let end = self.button(canvas, first, x, yes, inner, Command::ConfirmYes);
            self.button(canvas, first, end + 2, NO, inner, Command::ConfirmNo);
        } else {
            self.button(canvas, first, left + 2, yes, inner, Command::ConfirmYes);
            self.button(canvas, first + 1, left + 2, NO, inner, Command::ConfirmNo);
        }
        // The countdown at the bottom border's right, when it fits.
        let countdown = self.countdown.len();
        if let Some(x) = ResponsivePolicy::modal_countdown_column(left, outer, countdown) {
            let end = write(canvas, bottom, x - 1, " ", 1, &faces::CONFIRM_WINDOW);
            let end = write(
                canvas,
                bottom,
                end,
                &self.countdown,
                countdown,
                &faces::CONFIRM_COUNTDOWN,
            );
            write(canvas, bottom, end, " ", 1, &faces::CONFIRM_WINDOW);
        }
    }

    /// The buttons, the question and the countdown on the top row only.
    fn draw_compact(&mut self, canvas: &mut Canvas, width: usize) {
        if canvas.height() == 0 || width == 0 {
            return;
        }
        fill(canvas, 0, 0, width);
        // The buttons first, so they stay on screen however narrow.
        let yes = self.action.yes_label();
        let x = self.button(canvas, 0, 0, yes, width, Command::ConfirmYes);
        let x = self.button(canvas, 0, x + 1, NO, width, Command::ConfirmNo);
        let x = write(
            canvas,
            0,
            x + 1,
            self.action.question(),
            width,
            &faces::SEARCH_PROMPT,
        );
        write(
            canvas,
            0,
            x + 1,
            &self.countdown,
            width,
            &faces::CONFIRM_COUNTDOWN,
        );
    }

    /// Draw a button and record where it went; returns the column after it.
    fn button(
        &mut self,
        canvas: &mut Canvas,
        row: usize,
        x: usize,
        label: &str,
        max: usize,
        command: Command,
    ) -> usize {
        if x >= canvas.width() {
            return x;
        }
        let end = write(canvas, row, x, label, max, &faces::CONFIRM_BUTTON);
        self.buttons.push(ButtonHit {
            row,
            columns: x..end,
            command,
        });
        end
    }
}

/// The No button's label.
const NO: &str = "[n] Cancel";

/// Blank `columns` cells of `row` from `x` in the window's face.
fn fill(canvas: &mut Canvas, row: usize, x: usize, columns: usize) {
    if row >= canvas.height() {
        return;
    }
    let end = (x + columns).min(canvas.width());
    let mut x = x;
    while x < end {
        let run = (end - x).min(BLANK.len());
        x = canvas.text_face(row, x, &BLANK[..run], run, &faces::CONFIRM_WINDOW);
    }
}

/// Write `text` in the window's face with `face` over it; returns the
/// column after it.
fn write(
    canvas: &mut Canvas,
    row: usize,
    x: usize,
    text: &str,
    max: usize,
    face: &FaceSpec,
) -> usize {
    let end = canvas.text_face(row, x, text, max, &faces::CONFIRM_WINDOW);
    canvas.patch(row, x, end, Patch::face(face));
    end
}

/// Give columns `from..to` of `row` the window's face with `face` over it.
fn style(canvas: &mut Canvas, row: usize, from: usize, to: usize, face: &FaceSpec) {
    let window = canvas.style_of(&faces::CONFIRM_WINDOW);
    canvas.set_style(row, from, to, window);
    canvas.patch(row, from, to, Patch::face(face));
}

fn countdown_text(seconds: u64) -> String {
    format!("Cancels in {seconds} s")
}

#[cfg(test)]
mod tests;
