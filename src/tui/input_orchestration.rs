//! Existing input classification, burst ramps and focused-map adapters.
//! FrameInput retains the live queues; the runner retains phase order.

use super::interaction_input::InputEvent;
use super::*;

/// Which source owns the next input turn. Keeping this choice explicit lets
/// the runner preserve provenance while it arbitrates readiness and redraw.
// The event carries fixed admission evidence; boxing it would allocate for
// every terminal key. This is one bounded stack slot, not a collection.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Eq, PartialEq)]
pub(super) enum InputChoice {
    Event {
        event: InputEvent,
        from_deferred: bool,
    },
    Named(ViewCommand),
    ReadTerminal,
}

/// Cold or asynchronous owners that need a bounded poll before terminal input.
/// These are borrowed readiness facts, not additional jobs or queues.
pub(super) struct OwnerWaits {
    pub link_preview: bool,
    pub startup_buffers: bool,
}

/// Preserve the ordered notice and owner waits after result collection. False
/// returns to the loop so the relevant owner gets its ordinary guarded poll.
pub(super) fn wait_for_input(
    input: &frame_state::FrameInput,
    echo: &frame_state::FrameEcho,
    pace: &InputPace,
    owners: OwnerWaits,
    mut poll: impl FnMut(Duration) -> io::Result<bool>,
    entry_ready: impl FnOnce() -> Option<Duration>,
    controller_ready: impl FnOnce() -> bool,
) -> io::Result<bool> {
    let tail_wait = |wait| scroll_tail_wait(wait, &input.wheel_ramp, pace);
    if owners.link_preview && !poll(Duration::from_millis(1))? {
        return Ok(false);
    }
    if let Some(due) = input.which_key_due {
        if !poll(due.saturating_duration_since(Instant::now()))? {
            return Ok(false);
        }
    }
    if let Some((_, Some(until))) = &echo.notice {
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining.is_zero() || !poll(tail_wait(remaining.min(Duration::from_millis(100))))? {
            return Ok(false);
        }
    }
    if let Some(notice) = &echo.position_notice {
        if !poll(tail_wait(notice.until_next_phase(Instant::now())))? {
            return Ok(false);
        }
    }
    if echo.mtime_notice.is_some() && !poll(tail_wait(Duration::from_millis(100)))? {
        return Ok(false);
    }
    if matches!(&input.overlay, Overlay::FileInfo(info) if info.waiting())
        && !poll(Duration::from_millis(30))?
    {
        return Ok(false);
    }
    if owners.startup_buffers && !poll(Duration::from_millis(16))? {
        return Ok(false);
    }
    if let Some(interval) = entry_ready() {
        if !poll(interval)? {
            return Ok(false);
        }
    }
    // A coalesced wake is not a count of requests. Give a ready terminal
    // event its normal turn; otherwise admit another request next pass.
    if controller_ready() && !poll(Duration::ZERO)? {
        return Ok(false);
    }
    Ok(true)
}

/// Only the source hint belongs to C903's optional-work word. Other worker
/// causes retain their existing collection owners and never imply UI demand.
#[inline]
pub(super) fn source_results_dirty(mask: u64) -> u32 {
    if mask & crate::wake::SOURCE_RESULTS != 0 {
        frame_state::SOURCE_RESULTS_DIRTY
    } else {
        0
    }
}

/// Borrow notifying owners only. Unsupported owners keep their existing
/// kernel wait; quiet speculative/highlight workers retain their no-wake policy.
/// The runner supplies its local visit/entry slots without transferring them.
pub(super) fn result_readiness(
    runtime: &frame_state::SessionRuntime,
    local_owners_pending: bool,
) -> crossterm::event::ingress::ResultReadiness {
    use crossterm::event::ingress::ResultReadiness;
    let navigation = &runtime.navigation;
    let mode = navigation.result_readiness();
    let source = navigation
        .source_view
        .as_ref()
        .map_or(Some(false), SourceView::result_readiness);
    if runtime.frame.point_information.result_ready()
        || external::notices_ready()
        || runtime.file_monitor.result_ready()
        || runtime
            .frame
            .input
            .interaction_timing
            .collector
            .result_ready()
        || mode == Some(true)
        || source == Some(true)
        || runtime
            .frontend
            .as_ref()
            .is_some_and(frontend::Service::needs_poll)
    {
        return ResultReadiness::Ready;
    }
    let app = &navigation.app;
    let owner = if source.is_none() {
        Some("source search")
    } else if mode.is_none() {
        Some(navigation.uncovered_result_owner())
    } else if local_owners_pending {
        Some("local visit/entry")
    } else if navigation.pending_initial_source.is_some() {
        Some("initial source")
    } else if navigation.pending_source_open.is_some() {
        Some("source open")
    } else if navigation.startup_buffers.is_some() {
        Some("startup buffers")
    } else if navigation.stage_rx.is_some() {
        Some("document stage")
    } else if runtime.frame.display.initial_resource.pending() {
        Some("initial resource")
    } else if runtime.editor.pending() {
        Some("editor")
    } else if runtime.frame.interaction_dump.pending() {
        Some("statistics dump")
    } else if runtime.frame.hover_title.needs_poll() {
        Some("hover title")
    } else if runtime.frontend.is_some() {
        Some("frontend")
    } else if !runtime.frame.input.overlay.is_none() {
        Some("overlay")
    } else if runtime.frame.input.xref_pending.is_some() {
        Some("xref")
    } else if app.entries.is_some() {
        Some("entry controller")
    } else if app.link_preview.is_some() {
        Some("link preview")
    } else if app.viewport_preview.is_some() {
        Some("viewport preview")
    } else if app.search_work_pending() {
        Some("document search")
    } else {
        None
    };
    owner.map_or(ResultReadiness::Empty, ResultReadiness::UncoveredOwner)
}

/// Physical or inline-region resize precedes an eventless continuation. The
/// caller invokes this only while that command still owns the input turn.
pub(super) fn resize_before_named(
    winch: &resize_events::WinchFlag,
    surface: ScreenSize,
    output: &mut UiOutput,
) -> io::Result<Option<Event>> {
    if !winch.take() && !output.region_changed() {
        return Ok(None);
    }
    let (width, height) = output.size()?;
    Ok(
        ((width as usize, height as usize) != (surface.width, surface.height)
            || output.region_changed())
        .then_some(Event::Resize(width, height)),
    )
}

/// Read terminal input only after the frame has chosen that source. Deadline
/// expiry returns to owner collection instead of fabricating an input event.
pub(super) fn read_terminal(
    winch: &resize_events::WinchFlag,
    surface: ScreenSize,
    output: &mut UiOutput,
    flash_due: Option<Instant>,
    wheel_due: Option<Instant>,
    mut ready: impl FnMut() -> crossterm::event::ingress::ResultReadiness,
) -> io::Result<Option<InputEvent>> {
    if let Some(due) = flash_due {
        if !key_input::poll_checked(due.saturating_duration_since(Instant::now()), &mut ready)? {
            return Ok(None);
        }
    }
    if let Some(due) = wheel_due {
        if !key_input::poll_checked(due.saturating_duration_since(Instant::now()), &mut ready)? {
            return Ok(None);
        }
    }
    let mut worker_ready = false;
    let resize = resize_events::missed_resize(
        winch,
        surface,
        || {
            let ready = key_input::readiness_checked(Duration::ZERO, &mut ready)?;
            worker_ready = ready == key_input::Readiness::Worker;
            // Either source of readiness prevents missed-resize synthesis.
            Ok(ready != key_input::Readiness::Timeout)
        },
        || output.size(),
    )?;
    if worker_ready {
        return Ok(None);
    }
    if let Some(resize) = resize {
        Ok(Some(InputEvent::observed(
            resize,
            super::interaction_statistics::Kind::Resize,
            Instant::now(),
        )))
    } else if output.region_changed() {
        let (width, height) = output.size()?;
        Ok(Some(InputEvent::observed(
            Event::Resize(width, height),
            super::interaction_statistics::Kind::Resize,
            Instant::now(),
        )))
    } else {
        key_input::read_interruptible_checked(&mut ready)
    }
}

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
    key_input::poll(scroll_tail_wait(wait, ramp, pace))
}

fn scroll_tail_wait(wait: Duration, ramp: &WheelRamp, pace: &InputPace) -> Duration {
    ramp.tail_due(pace).map_or(wait, |due| {
        wait.min(due.saturating_duration_since(Instant::now()))
    })
}

pub(super) fn collect_scroll_burst(
    first: ScrollBurst,
    input: &mut frame_state::FrameInput,
    layout: window::FrameLayout,
    target: Option<window::MouseTarget>,
) -> io::Result<usize> {
    collect_scroll_burst_with(
        first,
        &mut input.deferred_event,
        &mut input.interaction_timing,
        &input.keymap,
        layout,
        target,
        || {
            if key_input::poll(Duration::ZERO)? {
                key_input::read_observed().map(Some)
            } else {
                Ok(None)
            }
        },
    )
}

fn collect_scroll_burst_with(
    first: ScrollBurst,
    deferred: &mut Option<InputEvent>,
    tracker: &mut interaction_timing::Tracker,
    keymap: &Keymap,
    layout: window::FrameLayout,
    target: Option<window::MouseTarget>,
    mut next_ready: impl FnMut() -> io::Result<Option<InputEvent>>,
) -> io::Result<usize> {
    let mut count = 1;
    while count < 256 && deferred.is_none() {
        let Some(next) = next_ready()? else { break };
        tracker.observe(&next);
        if ignored_input(&next.event) {
            tracker.discard(
                next,
                interaction_statistics::Outcome::NoChange,
                Instant::now(),
            );
            continue;
        }
        let matching = match &next.event {
            Event::Mouse(mouse) => {
                layout
                    .route_mouse(*mouse)
                    .filter(|routed| Some(routed.target) == target)
                    .and_then(|routed| ScrollBurst::from_event(&Event::Mouse(routed.event)))
                    == Some(first)
            }
            event => ScrollBurst::from_event(event) == Some(first),
        };
        if matching {
            count += 1;
            if let Some(command) = resolved_scroll_command(keymap, &next.event) {
                super::interaction_context::input_context(&next, keymap);
                super::interaction_context::input_command(&next, command);
            }
            tracker.absorb(next, Instant::now());
        } else {
            *deferred = Some(next);
        }
    }
    Ok(count)
}

fn resolved_scroll_command(keymap: &Keymap, event: &Event) -> Option<ViewCommand> {
    let Event::Key(key) = event else {
        // Body wheel motion currently has no named map admission to preserve.
        return None;
    };
    match keymap.resolve_single(*key) {
        KeyResolution::Command(command) => Some(command),
        _ => None,
    }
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
) -> MinorModes {
    let minor = overlay.key_mode().or_else(|| frame.focused(window_modes));
    minor.map_or_else(MinorModes::default, |mode| {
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
                | KeyMode::ChoiceList
        ) {
            MinorModes::from([KeyMode::Minibuffer, mode].as_slice())
        } else {
            MinorModes::from([mode].as_slice())
        }
    })
}

/// The focused window's minor modes, innermost last: at most three, held
/// inline so the per-key mode setup never allocates.
#[derive(Clone, Copy, Debug)]
pub(super) struct MinorModes {
    /// Slots past `len` are unused.
    modes: [KeyMode; 3],
    len: usize,
}

impl Default for MinorModes {
    fn default() -> Self {
        Self {
            modes: [KeyMode::Minibuffer; 3],
            len: 0,
        }
    }
}

impl MinorModes {
    fn push(&mut self, mode: KeyMode) {
        self.modes[self.len] = mode;
        self.len += 1;
    }
}

impl std::ops::Deref for MinorModes {
    type Target = [KeyMode];
    fn deref(&self) -> &[KeyMode] {
        &self.modes[..self.len]
    }
}

impl AsRef<[KeyMode]> for MinorModes {
    fn as_ref(&self) -> &[KeyMode] {
        self
    }
}

impl PartialEq for MinorModes {
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}

impl From<&[KeyMode]> for MinorModes {
    fn from(modes: &[KeyMode]) -> Self {
        let mut minor = Self::default();
        for mode in modes {
            minor.push(*mode);
        }
        minor
    }
}

/// Layer collection over entry input and survey beneath ordinary buffer input.
/// Overlays retain their own maps, so buffer actions never consume prompt keys.
pub(super) fn with_buffer_minor_modes(
    mut modes: MinorModes,
    survey: bool,
    picker: bool,
    card: bool,
    companion: bool,
) -> MinorModes {
    if picker && modes.last() == Some(&KeyMode::EntrySearch) {
        modes.push(KeyMode::Picker);
    }
    if modes.is_empty() {
        for (wanted, mode) in [
            (card, KeyMode::Card),
            (survey, KeyMode::Survey),
            (companion, KeyMode::CompanionPreview),
        ] {
            if wanted {
                modes.push(mode);
            }
        }
    }
    modes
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::interaction_input::Stamp;
    #[test]
    fn burst_followers_are_accounted_and_unmatched_stamp_is_held() {
        let started = Instant::now();
        let down = || Event::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        let observed = |id, event| {
            let kind = match event {
                Event::Resize(..) => super::super::interaction_statistics::Kind::Resize,
                _ => super::super::interaction_statistics::Kind::Key,
            };
            InputEvent::with_stamp(event, Some(Stamp { id, kind, started }))
        };
        let app = App::new("* Heading\nbody\n", Path::new("burst.org"), 100, 24);
        let mut tracker = interaction_timing::Tracker::default();
        tracker.enter(observed(1, down()), started);
        let mut events = [
            observed(2, down()),
            observed(
                3,
                Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Null,
                    KeyModifiers::NONE,
                    KeyEventKind::Release,
                )),
            ),
            observed(4, Event::Resize(54, 24)),
        ]
        .into_iter();
        let mut deferred = None;
        let count = collect_scroll_burst_with(
            ScrollBurst::Line(1),
            &mut deferred,
            &mut tracker,
            &Keymap::document_defaults(),
            app.frame_layout(),
            None,
            || Ok(events.next()),
        )
        .unwrap();
        assert_eq!(count, 2);
        assert_eq!(
            deferred.take().unwrap().stamp.unwrap(),
            Stamp {
                id: 4,
                kind: super::super::interaction_statistics::Kind::Resize,
                started
            }
        );
        assert_eq!(tracker.statistics.snapshot(80).version, 2);
        tracker.complete(Instant::now(), true, false);
        assert_eq!(tracker.statistics.snapshot(80).version, 3);
    }

    #[test]
    fn named_burst_followers_resolve_without_allocating_and_keep_their_event_ids() {
        let mut keymap = Keymap::document_defaults();
        keymap.set_modes(&crate::mode::ORG_MODE, &[], &[]);
        let started = Instant::now();
        let events = [
            (KeyCode::Down, ViewCommand::LineDown, "next-line"),
            (
                KeyCode::PageDown,
                ViewCommand::HalfPageDown,
                "scroll-up-half-command",
            ),
            (
                KeyCode::PageUp,
                ViewCommand::HalfPageUp,
                "scroll-down-half-command",
            ),
        ];
        let mut tracker = interaction_timing::Tracker::default();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for (index, (code, expected, name)) in events.into_iter().enumerate() {
                let id = index as u64 + 10;
                let event = InputEvent::with_stamp(
                    Event::Key(KeyEvent::new(code, KeyModifiers::NONE)),
                    Some(Stamp {
                        id,
                        kind: interaction_statistics::Kind::Key,
                        started,
                    }),
                );
                let resolved = resolved_scroll_command(&keymap, &event.event).unwrap();
                assert_eq!(resolved, expected);
                assert!(matches!(
                    super::super::interaction_context::input_command_record(&event, resolved),
                    Some(crate::event_trace::Record::Command { context, name: captured, .. })
                        if context.event_id == crate::event_trace::EventId(id) && captured == name
                ));
                super::super::interaction_context::input_command(&event, resolved);
                tracker.absorb(event, started);
                assert_eq!(
                    tracker.current_context().unwrap().event_id,
                    crate::event_trace::EventId(id)
                );
            }
            tracker.complete(started, true, false);
        });
        assert_eq!(allocations, 0);
        assert_eq!(
            tracker.statistics.count(
                interaction_statistics::Kind::Key,
                interaction_statistics::Outcome::Coalesced
            ),
            2
        );
        assert_eq!(
            tracker.statistics.count(
                interaction_statistics::Kind::Key,
                interaction_statistics::Outcome::Presented
            ),
            1
        );
    }
}
