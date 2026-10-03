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
    canvas::{Canvas, Patch},
    faces::{self, FaceSpec},
    keymap::Command,
    ScreenSize,
};
use crate::input_safety::sanitize_label;
use crossterm::event::{Event, KeyEvent, MouseButton, MouseEventKind};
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
                return Response::PassThrough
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
        let right = left + outer;
        let bottom = top + box_rows - 1;
        for row in top..=bottom {
            fill(canvas, row, left, outer);
            if row == top || row == bottom {
                let (first, last) = if row == top {
                    ("┌", "┐")
                } else {
                    ("└", "┘")
                };
                write(canvas, row, left, first, 1, &faces::CONFIRM_BORDER);
                for x in left + 1..right - 1 {
                    write(canvas, row, x, "─", 1, &faces::CONFIRM_BORDER);
                }
                write(canvas, row, right - 1, last, 1, &faces::CONFIRM_BORDER);
            } else {
                write(canvas, row, left, "│", 1, &faces::CONFIRM_BORDER);
                write(canvas, row, right - 1, "│", 1, &faces::CONFIRM_BORDER);
            }
        }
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
mod tests {
    use super::*;
    use crate::tui::keymap::{Keymap, Mode, Resolution};
    use crossterm::event::{KeyCode, KeyEventKind, KeyModifiers, MouseEvent};

    const URL: &str =
        "https://example.com/a/very/long/path/that/goes/on/and/on/for/a/while?query=1&other=two";

    fn open(now: Instant) -> Confirmation {
        Confirmation::new(ConfirmAction::OpenUrl(URL.to_owned()), now)
    }

    /// The keymap with `core/confirm-mode` active, as the event loop sets it.
    fn resolve(key: KeyEvent) -> Option<Command> {
        let mut keymap = Keymap::document_defaults();
        keymap.set_modes(&crate::mode::ORG_MODE, &[Mode::Confirm], &[]);
        match keymap.feed(key) {
            Resolution::Command(command) => Some(command),
            _ => None,
        }
    }

    fn key(code: KeyCode, modifiers: KeyModifiers) -> Event {
        Event::Key(KeyEvent::new(code, modifiers))
    }

    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> Event {
        Event::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        })
    }

    fn drawn(confirmation: &mut Confirmation, width: usize, height: usize) -> Vec<String> {
        let mut canvas = Canvas::new(width, height);
        confirmation.draw(&mut canvas, ScreenSize { width, height });
        canvas.text_rows()
    }

    #[test]
    fn infeasible_box_keeps_wrap_cache_and_feasible_box_uses_full_frame() {
        let mut confirmation = open(Instant::now());
        let normal = confirmation
            .layout(ScreenSize {
                width: 80,
                height: 30,
            })
            .unwrap();
        assert_eq!(normal.outer, 76);
        let old_width = confirmation.wrapped_width;
        let old_rows = confirmation.wrapped.clone();
        assert!(confirmation
            .layout(ScreenSize {
                width: 5,
                height: 4
            })
            .is_none());
        assert_eq!(
            (confirmation.wrapped_width, &confirmation.wrapped),
            (old_width, &old_rows)
        );
        let narrow = confirmation
            .layout(ScreenSize {
                width: 24,
                height: 8,
            })
            .unwrap();
        assert_eq!((narrow.outer, narrow.inner), (24, 20));
        let capped = confirmation
            .layout(ScreenSize {
                width: 81,
                height: 30,
            })
            .unwrap();
        assert_eq!(capped.outer, 76);
        let rows = drawn(&mut confirmation, 24, 8);
        assert!(rows.iter().take(7).any(|row| row.contains("[n] Cancel")));
        assert!(rows[7].trim().is_empty(), "echo remains outside modal");
    }

    #[test]
    fn y_answers_yes_and_n_q_esc_and_c_g_answer_no() {
        let confirmation = open(Instant::now());
        let answer = |event: Event| confirmation.respond(&event, resolve);
        assert_eq!(
            answer(key(KeyCode::Char('y'), KeyModifiers::NONE)),
            Response::Answer(Answer::Yes)
        );
        for event in [
            key(KeyCode::Char('n'), KeyModifiers::NONE),
            key(KeyCode::Char('q'), KeyModifiers::NONE),
            key(KeyCode::Esc, KeyModifiers::NONE),
            key(KeyCode::Char('g'), KeyModifiers::CONTROL),
        ] {
            assert_eq!(answer(event), Response::Answer(Answer::No));
        }
    }

    #[test]
    fn other_keys_and_the_view_bindings_do_nothing_while_open() {
        let confirmation = open(Instant::now());
        // `j` moves and `x` starts a prefix in the Org map below; `C-y` is
        // not `y`.
        for event in [
            key(KeyCode::Char('j'), KeyModifiers::NONE),
            key(KeyCode::Char('x'), KeyModifiers::NONE),
            key(KeyCode::Char('y'), KeyModifiers::CONTROL),
            key(KeyCode::Enter, KeyModifiers::NONE),
        ] {
            assert_eq!(confirmation.respond(&event, resolve), Response::Keep);
        }
    }

    #[test]
    fn pointer_motion_releases_the_wheel_and_stray_clicks_keep_it_open() {
        let mut confirmation = open(Instant::now());
        drawn(&mut confirmation, 100, 30);
        for event in [
            mouse(MouseEventKind::Moved, 50, 14),
            mouse(MouseEventKind::Up(MouseButton::Left), 50, 14),
            mouse(MouseEventKind::Drag(MouseButton::Left), 50, 14),
            mouse(MouseEventKind::ScrollDown, 50, 14),
            mouse(MouseEventKind::Down(MouseButton::Left), 0, 0),
            mouse(MouseEventKind::Down(MouseButton::Right), 50, 14),
        ] {
            assert_eq!(confirmation.respond(&event, resolve), Response::Keep);
        }
        assert_eq!(
            confirmation.respond(&Event::Resize(80, 24), resolve),
            Response::PassThrough
        );
        assert_eq!(
            confirmation.respond(&Event::FocusGained, resolve),
            Response::PassThrough
        );
    }

    #[test]
    fn a_click_on_a_button_answers_with_its_command() {
        let mut confirmation = open(Instant::now());
        for (width, height) in [(100, 30), (54, 30), (30, 30), (30, 10), (20, 12), (40, 3)] {
            let rows = drawn(&mut confirmation, width, height);
            for (label, answer) in [("[y] Open", Answer::Yes), ("[n] Cancel", Answer::No)] {
                let (row, column) = rows
                    .iter()
                    .enumerate()
                    .find_map(|(row, text)| {
                        text.find(label)
                            .map(|byte| (row, text[..byte].chars().count()))
                    })
                    .unwrap_or_else(|| panic!("{label} not drawn at {width}x{height}: {rows:#?}"));
                let click = mouse(
                    MouseEventKind::Down(MouseButton::Left),
                    column as u16 + 1,
                    row as u16,
                );
                assert_eq!(
                    confirmation.respond(&click, resolve),
                    Response::Answer(answer),
                    "{label} at {width}x{height}"
                );
            }
        }
    }

    #[test]
    fn the_whole_target_is_shown_wrapped_and_sanitized() {
        let mut confirmation = Confirmation::new(
            ConfirmAction::OpenUrl(format!("{URL}\u{1b}[31m\u{202e}")),
            Instant::now(),
        );
        for (width, height) in [(100, 30), (54, 30), (30, 30)] {
            let rows = drawn(&mut confirmation, width, height);
            let text: String = rows
                .iter()
                .filter_map(|row| {
                    let inside = row.split('│').nth(1)?;
                    Some(inside.trim().to_owned())
                })
                .collect();
            assert!(
                text.contains(&format!("{URL}?[31m?")),
                "{width}x{height}: {rows:#?}"
            );
            assert!(rows.iter().any(|row| row.contains("Open link in browser?")));
            assert!(rows.iter().any(|row| row.contains("Cancels in 5 s")));
            assert!(rows.iter().all(|row| !row.contains('\u{1b}')));
        }
    }

    #[test]
    fn a_frame_too_short_for_the_target_ends_it_with_an_ellipsis() {
        let mut confirmation = open(Instant::now());
        let rows = drawn(&mut confirmation, 30, 6);
        assert!(rows[2].contains('…'), "{rows:#?}");
        assert!(rows[3].contains("[n] Cancel"), "{rows:#?}");
        // The echo area row stays free.
        assert_eq!(rows[5].trim(), "");
    }

    #[test]
    fn the_countdown_steps_each_second_and_answers_no_at_the_deadline() {
        let start = Instant::now();
        let mut confirmation = open(start);
        let second = Duration::from_secs(1);
        assert_eq!(confirmation.due(), start + second);
        assert_eq!(confirmation.tick(start + second / 2), Tick::Unchanged);
        assert_eq!(confirmation.tick(start + second), Tick::Changed);
        assert!(drawn(&mut confirmation, 100, 30)
            .iter()
            .any(|row| row.contains("Cancels in 4 s")));
        assert_eq!(confirmation.due(), start + 2 * second);
        assert_eq!(confirmation.tick(start + 4 * second), Tick::Changed);
        assert!(drawn(&mut confirmation, 100, 30)
            .iter()
            .any(|row| row.contains("Cancels in 1 s")));
        assert_eq!(confirmation.due(), start + TIMEOUT);
        assert_eq!(
            confirmation.tick(start + TIMEOUT - Duration::from_millis(1)),
            Tick::Unchanged
        );
        assert_eq!(confirmation.tick(start + TIMEOUT), Tick::Expired);
        assert_eq!(
            confirmation.action(),
            &ConfirmAction::OpenUrl(URL.to_owned())
        );
    }

    #[test]
    fn a_warm_redraw_allocates_nothing() {
        let mut confirmation = open(Instant::now());
        let screen = ScreenSize {
            width: 54,
            height: 30,
        };
        let mut canvas = Canvas::new(screen.width, screen.height);
        confirmation.draw(&mut canvas, screen);
        let ((), count) = crate::alloc_count::count_allocations(|| {
            canvas.begin_frame(screen.width, screen.height);
            confirmation.draw(&mut canvas, screen);
        });
        assert_eq!(count, 0);
    }

    #[test]
    fn key_releases_never_reach_it() {
        // The loop drops releases before any handler (`ignored_input`);
        // a release that got here would still not answer.
        let confirmation = open(Instant::now());
        let mut release = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE);
        release.kind = KeyEventKind::Release;
        assert_eq!(
            confirmation.respond(&Event::Key(release), resolve),
            Response::Keep
        );
    }
}
