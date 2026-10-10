//! Existing input classification, burst ramps and focused-map adapters.
//! The parent event loop retains live queues, phase order and state owners.

use super::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ScrollBurst {
    Line(isize),
    Page(isize),
    Wheel(isize, u16),
}

impl ScrollBurst {
    pub(super) fn from_event(event: &Event) -> Option<Self> {
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release && key.modifiers.is_empty() => {
                match key.code {
                    KeyCode::Up => Some(Self::Line(-1)),
                    KeyCode::Down => Some(Self::Line(1)),
                    KeyCode::PageUp => Some(Self::Page(-1)),
                    KeyCode::PageDown => Some(Self::Page(1)),
                    _ => None,
                }
            }
            Event::Mouse(mouse) if mouse.modifiers.is_empty() => {
                wheel_direction(mouse.kind).map(|direction| Self::Wheel(direction, mouse.row))
            }
            _ => None,
        }
    }

    pub(super) fn amount(self, count: usize, page: usize) -> isize {
        let (direction, step) = match self {
            Self::Line(direction) => (direction, 1),
            Self::Page(direction) => (direction, half_page(page)),
            Self::Wheel(direction, _) => (direction, 1),
        };
        direction * step as isize * count as isize
    }

    pub(super) fn wheel_direction(self) -> Option<isize> {
        match self {
            Self::Wheel(direction, _) => Some(direction),
            _ => None,
        }
    }

    /// The motion this burst's input is, for the window's input pace.
    pub(super) fn motion(self) -> Motion {
        match self {
            Self::Line(direction) => Motion::Line(direction),
            Self::Page(direction) => Motion::Page(direction),
            Self::Wheel(direction, _) => Motion::Wheel(direction),
        }
    }
}

const WHEEL_TAIL_IDLE: Duration = Duration::from_millis(75);
/// Page presses at most this far apart (per press) ramp the page step.
const PAGE_RAMP_GAP: Duration = Duration::from_millis(80);

/// The page step: half a page, growing to a whole page while page presses
/// in one direction repeat fast (the window's input pace says how fast).
#[derive(Default)]
pub(super) struct PageRamp {
    streak: usize,
}

impl PageRamp {
    pub(super) fn push(
        &mut self,
        pace: &mut InputPace,
        direction: isize,
        count: usize,
        viewport: usize,
        now: Instant,
    ) -> isize {
        let gap = pace.step(Motion::Page(direction), count, now);
        if gap.is_none_or(|gap| gap > PAGE_RAMP_GAP) {
            self.streak = 0;
        }
        let mut amount = 0;
        for _ in 0..count {
            self.streak = self.streak.saturating_add(1);
            let step = match self.streak {
                1..=3 => half_page(viewport),
                4 => (viewport * 3).div_ceil(4).max(1),
                _ => viewport.max(1),
            };
            amount += direction * step as isize;
        }
        amount
    }
}

/// The wheel step: one row, up to four while wheel ticks in one direction
/// come fast (the window's input pace says how fast), then a tail that
/// slows down once the ticks stop. Any other input ends the tail.
#[derive(Default)]
pub(super) struct WheelRamp {
    direction: isize,
    speed: usize,
    tail_speed: usize,
    tail_at: Option<Instant>,
}

impl WheelRamp {
    pub(super) fn push(
        &mut self,
        pace: &mut InputPace,
        direction: isize,
        count: usize,
        now: Instant,
    ) -> isize {
        let gap = pace.step(Motion::Wheel(direction), count, now);
        let target = match gap {
            Some(gap) if gap <= Duration::from_millis(15) => 4,
            Some(gap) if gap <= Duration::from_millis(30) => 3,
            Some(gap) if gap <= Duration::from_millis(55) => 2,
            _ if count > 1 => 2,
            _ => 1,
        };
        if gap.is_none_or(|gap| gap > WHEEL_TAIL_IDLE) {
            self.speed = 1;
        }
        let mut amount = 0;
        for tick in 0..count {
            if tick > 0 || gap.is_some() {
                self.speed = if self.speed < target {
                    self.speed + 1
                } else {
                    target
                };
            }
            amount += direction * self.speed as isize;
        }
        self.direction = direction;
        self.tail_speed = self.speed.saturating_sub(1);
        self.tail_at = (self.tail_speed > 0).then_some(now + WHEEL_TAIL_IDLE);
        amount
    }

    /// When the tail's next step is due, while the wheel run lasts.
    pub(super) fn tail_due(&self, pace: &InputPace) -> Option<Instant> {
        self.tail_at.filter(|_| pace.in_run(Motion::Wheel(0)))
    }

    pub(super) fn take_due(&mut self, pace: &mut InputPace, now: Instant) -> Option<isize> {
        self.tail_due(pace).filter(|&due| now >= due)?;
        let amount = self.direction * self.tail_speed as isize;
        self.tail_speed -= 1;
        self.tail_at = (self.tail_speed > 0).then_some(now + Duration::from_millis(25));
        pace.scrolled(now);
        Some(amount)
    }
}

/// Movement in the window: its buffer's view.
pub(super) fn window_motion(nav: &mut Navigation) -> &mut dyn PointMotion {
    match &mut nav.source_view {
        Some(view) => view,
        None => &mut nav.app,
    }
}

/// A wheel burst for the pane under the pointer (`tree` true for a window's
/// outline companion), keeping companion and contents in step. Every window,
/// selected or not, scrolls through this one path.
pub(super) fn wheel_pane(view: &mut dyn window::CompanionView, tree: Option<bool>, amount: isize) {
    view.pointer_window(tree);
    if amount != 0 {
        // Over a shown companion the tree scrolls, as a wheel event over
        // the selected window's tree does; otherwise the contents scroll.
        match view.tree_motion().filter(|_| tree == Some(true)) {
            Some(mut companion) => companion.scroll(amount),
            None => view.apply_scroll_burst(ScrollBurst::Wheel(amount.signum(), 0), amount),
        }
    }
    window::synchronize_companion(view);
    view.pointer_window(None);
}

pub(super) fn poll_before_scroll_tail(
    wait: Duration,
    ramp: &WheelRamp,
    pace: &InputPace,
) -> io::Result<bool> {
    let wait = ramp.tail_due(pace).map_or(wait, |due| {
        wait.min(due.saturating_duration_since(Instant::now()))
    });
    key_input::poll(wait)
}

pub(super) fn collect_scroll_burst(
    first: ScrollBurst,
    deferred: &mut Option<Event>,
    layout: window::FrameLayout,
    target: Option<window::MouseTarget>,
) -> io::Result<usize> {
    let mut count = 1;
    while count < 256 && deferred.is_none() && key_input::poll(Duration::ZERO)? {
        let next = key_input::read()?;
        if ignored_input(&next) {
            continue;
        }
        let routed = match next {
            Event::Mouse(mouse) => layout
                .route_mouse(mouse)
                .filter(|routed| Some(routed.target) == target)
                .map(|routed| Event::Mouse(routed.event)),
            _ => Some(next.clone()),
        };
        if routed.as_ref().and_then(ScrollBurst::from_event) == Some(first) {
            count += 1;
        } else {
            *deferred = Some(next);
        }
    }
    Ok(count)
}

/// The live contents window's interaction mode, supplied to frame dispatch.
pub(super) fn window_minor_mode(nav: &Navigation) -> Option<KeyMode> {
    if let Some(view) = &nav.source_view {
        view.input_mode()
    } else if nav.app.entries.is_some() {
        Some(KeyMode::EntrySearch)
    } else if nav.app.tree_search().is_some() {
        Some(KeyMode::TreeSearch)
    } else if let Some(search) = nav.app.search() {
        Some(if search.mode == SearchMode::Lines {
            KeyMode::Isearch
        } else {
            KeyMode::HeadingSearch
        })
    } else {
        nav.app.tree_only().then_some(KeyMode::Tree)
    }
}

/// The focused window's maps, innermost last, with frame overlays taking
/// precedence and minibuffer editing available to every search and picker.
pub(super) fn active_minor_modes(
    frame: &window::Frame,
    overlay: &Overlay,
    window_modes: impl FnOnce(window::WindowId) -> Option<KeyMode>,
) -> Vec<KeyMode> {
    let minor = overlay.key_mode().or_else(|| frame.focused(window_modes));
    minor.map_or_else(Vec::new, |mode| {
        if matches!(
            mode,
            KeyMode::EntrySearch
                | KeyMode::Zoxide
                | KeyMode::Isearch
                | KeyMode::HeadingSearch
                | KeyMode::TreeSearch
                | KeyMode::MarkSearch
                | KeyMode::FindFile
                | KeyMode::BufferSearch
                | KeyMode::CommandPalette
                | KeyMode::Xref
                | KeyMode::ThemePicker
        ) {
            vec![KeyMode::Minibuffer, mode]
        } else {
            vec![mode]
        }
    })
}

/// Layer collection over entry input and survey beneath ordinary buffer input.
/// Overlays retain their own maps, so buffer actions never consume prompt keys.
pub(super) fn with_buffer_minor_modes(
    mut modes: Vec<KeyMode>,
    survey: bool,
    picker: bool,
    card: bool,
) -> std::borrow::Cow<'static, [KeyMode]> {
    if picker && modes.last() == Some(&KeyMode::EntrySearch) {
        modes.push(KeyMode::Picker);
    }
    if modes.is_empty() {
        return std::borrow::Cow::Borrowed(match (card, survey) {
            (true, true) => &[KeyMode::Card, KeyMode::Survey],
            (true, false) => &[KeyMode::Card],
            (false, true) => &[KeyMode::Survey],
            (false, false) => &[],
        });
    }
    std::borrow::Cow::Owned(modes)
}

/// A focus transition cancels the old window's prefix even when both
/// windows use identical maps. Selecting it again leaves the prefix intact.
pub(super) fn select_input_window(
    frame: &mut window::Frame,
    target: window::MouseTarget,
    keymap: &mut Keymap,
    which_key_due: &mut Option<Instant>,
    which_key_visible: &mut bool,
) -> bool {
    let Some(focus) = target.focus() else {
        return false;
    };
    let left = frame.selected();
    if !frame.focus(focus) {
        return false;
    }
    keymap.select_window(left, frame.selected());
    *which_key_due = None;
    *which_key_visible = false;
    true
}

/// Most input held while the first source file opens or a command waits
/// for a stage ([`Navigation::stage_wait`]); mouse motion is dropped.
pub(super) const MAX_TYPEAHEAD: usize = 256;

/// What becomes of input given while the window waits: for the first
/// source file to open, or for a stage a command waits for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TypeaheadInput {
    /// `q`: while the first file opens, it quits at once rather than after
    /// the file has opened; behind a waiting command it waits like any key.
    Quit,
    /// Keys, clicks and wheel events wait, then run in order.
    Queue,
    Resize(u16, u16),
    /// Pointer motion and focus changes carry nothing to replay.
    Ignore,
}

pub(super) fn typeahead_input(input: &Event) -> TypeaheadInput {
    match input {
        Event::Key(key) if key.modifiers.is_empty() && key.code == KeyCode::Char('q') => {
            TypeaheadInput::Quit
        }
        Event::Key(_) | Event::Paste(_) => TypeaheadInput::Queue,
        Event::Mouse(mouse) => match mouse.kind {
            MouseEventKind::Moved | MouseEventKind::Drag(_) => TypeaheadInput::Ignore,
            _ => TypeaheadInput::Queue,
        },
        Event::Resize(width, height) => TypeaheadInput::Resize(*width, *height),
        _ => TypeaheadInput::Ignore,
    }
}

/// Key releases and bare modifier presses carry no command. Terminals that
/// speak the kitty keyboard protocol (kitty, foot, WezTerm, Ghostty) send them
/// around every key press, so the event loop drops them before any handler.
pub(super) fn ignored_input(input: &Event) -> bool {
    matches!(input, Event::Key(key)
        if key.kind == KeyEventKind::Release || matches!(key.code, KeyCode::Modifier(_)))
}

/// Whether `input` is a key press or repeat (never a release) that the
/// keymap's override scope binds to quit, such as `M--` in its legacy Alt
/// and kitty-protocol forms.
pub(super) fn override_quits(keymap: &mut Keymap, input: &Event) -> bool {
    matches!(input, Event::Key(key)
        if key.kind != KeyEventKind::Release
            && keymap.override_command(*key) == Some(ViewCommand::Quit))
}

pub(super) fn cancels_pending_open(input: &Event) -> bool {
    matches!(input, Event::Key(key) if key.code == KeyCode::Esc
        || key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('g'))
}

pub(super) fn clears_echo(input: &Event) -> bool {
    match input {
        Event::Key(key) => key.kind != KeyEventKind::Release,
        Event::Mouse(mouse) => matches!(
            mouse.kind,
            MouseEventKind::ScrollUp
                | MouseEventKind::ScrollDown
                | MouseEventKind::Moved
                | MouseEventKind::Down(_)
                | MouseEventKind::Drag(_)
        ),
        _ => false,
    }
}

/// Whether `input` runs a command, so the message the previous command left
/// in the shown buffer's echo area goes: key presses (movement, `b`, `q` and
/// the rest) other than `C-l`, which only recenters, plus wheel scrolls and
/// clicks. Pointer motion and button releases keep it, so a message a click
/// leaves outlives its own release.
pub(super) fn clears_buffer_echo(input: &Event) -> bool {
    match input {
        Event::Key(key) => {
            key.kind != KeyEventKind::Release
                && !(key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('l'))
        }
        Event::Mouse(mouse) => matches!(
            mouse.kind,
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown | MouseEventKind::Down(_)
        ),
        _ => false,
    }
}

/// Whether `input` asks for a full repaint: `C-l` outside a minibuffer or
/// picker.
pub(super) fn refreshes_screen(input: &Event, minibuffer_open: bool) -> bool {
    !minibuffer_open
        && matches!(input, Event::Key(key) if key.code == KeyCode::Char('l')
            && key.modifiers == KeyModifiers::CONTROL
            && key.kind != KeyEventKind::Release)
}
