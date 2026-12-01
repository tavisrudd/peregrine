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
    if let Some(due) = input.input_deadline
        && !poll(due.at().saturating_duration_since(Instant::now()))?
    {
        return Ok(false);
    }
    if let Some((_, Some(until))) = &echo.notice {
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining.is_zero() || !poll(tail_wait(remaining.min(Duration::from_millis(100))))? {
            return Ok(false);
        }
    }
    if let Some(notice) = &echo.position_notice
        && !poll(tail_wait(notice.until_next_phase(Instant::now())))?
    {
        return Ok(false);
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
    if let Some(interval) = entry_ready()
        && !poll(interval)?
    {
        return Ok(false);
    }
    // A coalesced wake is not a count of requests. Give a ready terminal
    // event its normal turn; otherwise admit another request next pass.
    Ok(!controller_ready() || poll(Duration::ZERO)?)
}

/// Owner bits name results but cannot gate collection. A publication with a
/// missing bit still drains source results; it never implies UI demand.
#[inline]
pub(super) fn source_results_dirty(mask: u64, publication: bool) -> u32 {
    if publication || mask & crate::wake::SOURCE_RESULTS != 0 {
        frame_state::SOURCE_RESULTS_DIRTY
    } else {
        0
    }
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
) -> io::Result<Option<InputEvent>> {
    if let Some(due) = flash_due
        && !key_input::poll(due.saturating_duration_since(Instant::now()))?
    {
        return Ok(None);
    }
    if let Some(due) = wheel_due
        && !key_input::poll(due.saturating_duration_since(Instant::now()))?
    {
        return Ok(None);
    }
    let mut worker_ready = false;
    let resize = resize_events::missed_resize(
        winch,
        surface,
        || {
            let ready = key_input::readiness(Duration::ZERO)?;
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
        key_input::read_interruptible()
    }
}

/// What the ordered normalisation rules leave of one terminal input.
pub(super) enum Normalised {
    /// Routing and dispatch receive this (possibly resized) input.
    Route(Event),
    /// An earlier owner consumed the input; the turn ends with this result.
    End(frame_state::Turn),
}

/// Apply the ordered rules that decide which owner sees a terminal input
/// before routing: region and wake admission, cancellations, override quit,
/// screen resets and pacing, paste modes, overlay entry and the holds. Each
/// rule reads its owner's facts before any later rule mutates them.
pub(super) fn normalise_input(
    runtime: &mut frame_state::SessionRuntime,
    mut input: Event,
    from_deferred: bool,
    winch: &resize_events::WinchFlag,
    output: &mut UiOutput,
    root_path: &mut PathBuf,
    pending_entries: &mut Option<entry_view::Opening>,
) -> io::Result<Normalised> {
    use Normalised::End;
    use frame_state::Turn::{Continue, Redraw};
    let terminal_changed = if matches!(input, Event::Resize(..)) && output.inline() {
        let (width, height) = output.size()?;
        input = Event::Resize(width, height);
        output.region_changed()
    } else {
        false
    };
    if runtime.frame.admit_terminal_wake(
        frame_state::WakeInput::AfterSnapshot(&input),
        !terminal_changed,
        Trigger::Wake,
    ) {
        #[cfg(test)]
        effect("wake");
        return Ok(End(Continue));
    }
    runtime.frame.display.timer.input_with_wait(
        Instant::now(),
        Trigger::of(&input),
        runtime.frame.input.interaction_timing.current_wait(),
    );
    if runtime.frame.input.xref_pending.is_some() && cancels_pending_search(&input) {
        // The user moved on: drop the search (cancelling its jobs) and
        // handle the input as usual.
        runtime.frame.input.xref_pending = None;
    }
    if ignored_input(&input) {
        interaction_context::disposition(crate::event_trace::InputDispositionKind::Ignored, None);
        runtime
            .frame
            .input
            .interaction_timing
            .cancel_current(InteractionOutcome::NoChange, Instant::now());
        #[cfg(test)]
        effect("ignored");
        return Ok(End(Continue));
    }
    if let Some(invocation) = runtime.navigation.primary.pick_invocation.as_mut() {
        invocation.on_input(&input, runtime.navigation.app.entries.as_mut());
    }
    if runtime.navigation.app.entries.is_some()
        && runtime
            .frame
            .input
            .interrupt_acceptance(&input, from_deferred)
    {
        if let Some(entries) = &mut runtime.navigation.app.entries {
            entries.cancel_accept();
        }
        #[cfg(test)]
        effect("acceptance-interrupted");
    }
    if !matches!(
        input,
        Event::Key(KeyEvent {
            code: KeyCode::Null,
            ..
        })
    ) && matches!(input, Event::Key(_) | Event::Mouse(_))
        && let Some(service) = &mut runtime.frontend
    {
        service.input_supersedes(&mut runtime.navigation.pending_source_open);
    }
    // Override keys (`M--` and `C-M-g` exit) run before startup, overlays, pickers,
    // prompts and searches see the key. Returning drops every job and
    // overlay and restores the terminal, exactly like `x q`.
    if let Some((command, intent)) = override_exit(&mut runtime.frame.input.keymap, &input) {
        interaction_context::resolved_keymap(&runtime.frame.input.keymap);
        runtime.admit_command(command);
        #[cfg(test)]
        effect("override-quit");
        return Ok(End(runtime.request_user_quit(intent, Instant::now())));
    }
    if let Some(root) = runtime.navigation.take_launcher_accepted_root() {
        *root_path = root;
    }
    // C-l repaints the whole frame only in a document or source view; in a
    // minibuffer or picker it keeps its own meaning (the file picker's
    // parent directory, recentering a search).
    let minibuffer_open = !runtime.frame.input.overlay.is_none()
        || runtime
            .navigation
            .input_mode()
            .is_some_and(|mode| mode != KeyMode::Tree);
    let refreshes =
        matches!(input, Event::FocusGained) || refreshes_screen(&input, minibuffer_open);
    // A size that no longer matches the terminal becomes a resize event
    // here, before anything reads the requested size; the input is replayed
    // next (the read above always leaves the deferred event empty), and a
    // replayed C-l refreshes the tmux clients then.
    let checks_size = winch.take() || refreshes;
    let (resized, replay) =
        resize_on_size_change(input, checks_size, runtime.frame.display.surface, || {
            output.size()
        });
    input = resized;
    let replay = if output.region_changed() && !matches!(input, Event::Resize(..)) {
        let (width, height) = output.size()?;
        let prior = std::mem::replace(&mut input, Event::Resize(width, height));
        Some(prior)
    } else {
        replay
    };
    if replay.is_some() {
        runtime.frame.input.deferred_event = replay.map(InputEvent::synthetic);
        #[cfg(test)]
        effect("replay");
    } else if refreshes {
        runtime
            .navigation
            .tmux_refresh
            .request(runtime.navigation.tmux_pane.as_deref());
        #[cfg(test)]
        effect("tmux-refresh");
    }
    let focus_gained = matches!(input, Event::FocusGained);
    let manual_refresh = refreshes_screen(&input, minibuffer_open);
    if matches!(input, Event::Key(_) | Event::Mouse(_) | Event::Resize(..)) {
        let now = Instant::now();
        if runtime
            .navigation
            .pace
            .input(now, runtime.frame.display.frame_rate.interval())
        {
            // The first input after a pause draws at once, even right
            // after a background frame; only later inputs are paced.
            runtime.frame.display.restart_cadence();
        }
    }
    // The frame takes the terminal's size; the selected window's view
    // takes its own allocation, so every resize path below fits it.
    let surface = runtime.frame.display.surface;
    let terminal_resized = match input {
        Event::Resize(w, h) => (w as usize, h as usize) != (surface.width, surface.height),
        _ => false,
    };
    if let Event::Resize(width, height) = input {
        runtime.frame.optional_dirty |= frame_state::PREVIEW_READY_DIRTY;
        if let Some(entries) = runtime.navigation.app.entries.as_mut() {
            entries.dirty |= entry_view::ENTRY_GEOMETRY | entry_view::ENTRY_DELIVERY;
        }
        let size = runtime.lay_out_windows(ScreenSize {
            width: width as usize,
            height: height as usize,
        });
        input = Event::Resize(size.width as u16, size.height as u16);
    }
    if matches!(input, Event::Resize(..)) || focus_gained || manual_refresh {
        // Worker wakes can leave an unchanged-size resize queued. Keep the
        // accepted terminal image for that layout-only event; clearing it
        // would flash every unrelated pane.
        let change = if terminal_resized {
            frame_state::ScreenChange::Resize
        } else if manual_refresh {
            frame_state::ScreenChange::Refresh
        } else if focus_gained {
            frame_state::ScreenChange::Focus
        } else {
            frame_state::ScreenChange::Layout
        };
        #[cfg(test)]
        effect(change.name());
        runtime.frame.display.screen_changed(change);
        runtime.frame.display.redraw.request();
    }
    if matches!(input, Event::Paste(_)) {
        let maps = &mut runtime.frame.input;
        activate_key_modes(&runtime.navigation, &maps.overlay, &mut maps.keymap);
        #[cfg(test)]
        effect("paste-modes");
    }
    if overlay::dispatch_entry_event(runtime, &input) {
        runtime.frame.optional_dirty |= frame_state::PREVIEW_READY_DIRTY;
        #[cfg(test)]
        effect("entry-event");
        return Ok(End(
            finish_overlay_work(runtime, pending_entries).unwrap_or(Redraw)
        ));
    }
    if runtime.launcher_opening() {
        let bury = match &input {
            Event::Key(key) if key.kind != KeyEventKind::Release => runtime
                .frame
                .input
                .keymap
                .command_in(keymap::Scope::Minor(keymap::Mode::EntrySearch), *key)
                .filter(|command| {
                    matches!(command, ViewCommand::BuryBuffer | ViewCommand::KillBuffer)
                }),
            _ => None,
        };
        if let Some(command) = bury {
            runtime.admit_command(command);
            #[cfg(test)]
            effect("launcher-bury");
            // Leaving the launcher while its target opens cancels.
            return Ok(End(
                runtime.request_user_quit(ExitIntent::Cancel, Instant::now())
            ));
        }
        #[cfg(test)]
        effect("launcher-hold");
        let held = runtime.hold_input(input, frame_state::HoldReason::Waiting);
        return Ok(End(held));
    }
    if runtime.frame.input.pending_cursor.is_some()
        && cancels_pending_open(&input)
        && matches!(&input, Event::Key(key) if key.kind != KeyEventKind::Release)
    {
        interaction_context::legacy_handler(
            "cancel-pending-cursor",
            runtime.navigation.telemetry_path(),
        );
        cursor_dispatch::cancel_pending(runtime);
        #[cfg(test)]
        effect("cursor-cancel");
        return Ok(End(Continue));
    }
    let selection_pending = runtime
        .navigation
        .app
        .entries
        .as_ref()
        .is_some_and(entry_view::EntryWindow::selection_pending);
    let cancel_selection = selection_pending
        && matches!(&input,
            Event::Key(key) if key.kind != KeyEventKind::Release
                && runtime.frame.input.keymap.command_in(
                    keymap::Scope::Minor(keymap::Mode::EntrySearch), *key
                ) == Some(ViewCommand::BuryBuffer));
    if cancel_selection {
        if let Some(entries) = runtime.navigation.app.entries.as_mut() {
            entries.cancel_selection_input();
        }
        runtime
            .frame
            .input
            .cancel_typeahead(InteractionOutcome::Cancelled);
        #[cfg(test)]
        effect("selection-cancel");
    }
    if selection_pending && !cancel_selection
        || runtime.frame.input.behind_typeahead(from_deferred)
        || runtime.input_waits()
    {
        let reason = if runtime.navigation.pending_initial_source.is_some()
            || runtime.frame.display.initial_resource.pending()
        {
            frame_state::HoldReason::InitialLoad
        } else {
            frame_state::HoldReason::Waiting
        };
        #[cfg(test)]
        effect("hold");
        return Ok(End(runtime.hold_input(input, reason)));
    }
    #[cfg(test)]
    effect("route");
    Ok(Normalised::Route(input))
}

/// Whether `input` means the user moved on from a pending `M-.` search: a
/// key press, a click or the wheel, not pointer motion.
fn cancels_pending_search(input: &Event) -> bool {
    match input {
        Event::Key(key) => key.kind != KeyEventKind::Release,
        Event::Mouse(mouse) => !matches!(
            mouse.kind,
            MouseEventKind::Moved | MouseEventKind::Up(_) | MouseEventKind::Drag(_)
        ),
        _ => false,
    }
}

#[cfg(test)]
thread_local! {
    /// Order oracle for the scripted loop tests, off unless a test enables
    /// it: each normalisation effect, in the order the rules applied them.
    pub(super) static EFFECTS: std::cell::RefCell<Option<Vec<&'static str>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn effect(name: &'static str) {
    EFFECTS.with_borrow_mut(|effects| effects.iter_mut().for_each(|list| list.push(name)));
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
    if amount != 0 {
        view.revalidate_link_hover(tree);
    }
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

/// Activate the focused window's maps before keymap input.
pub(super) fn activate_key_modes(nav: &Navigation, overlay: &Overlay, keymap: &mut Keymap) {
    let minors = active_minor_modes(&MinorModeFacts::of(nav, overlay, keymap), ActiveFor::Keys);
    keymap.set_modes(nav.major_mode(), &minors);
}

/// The live contents window's interaction mode, supplied to frame dispatch.
pub(super) fn window_minor_mode(nav: &Navigation) -> Option<KeyMode> {
    nav.selected_view().window_key_mode()
}

/// What decides the selected window's active minor modes: the frame
/// overlay, the window's own input mode and its buffer-local modes. The
/// one rule over them is [`active_minor_modes`].
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct MinorModeFacts {
    pub region: bool,
    /// The frame overlay's mode, and whether it hosts entries over the
    /// window (a picker whose commands `M-x` may run).
    pub overlay: Option<KeyMode>,
    pub overlay_hosts: bool,
    /// The window's input mode other than the tree: a search or its
    /// directory entries.
    pub window: Option<KeyMode>,
    pub tree_focused: bool,
    /// A selection session collects the directory entries.
    pub picker: bool,
    pub card: bool,
    /// The buffer-local minor modes on in the window's buffer.
    pub buffer: super::keymap::EnabledModes,
    /// A link preview companion the user opened.
    pub companion: bool,
    /// The minor modes the user switched on in the window.
    pub enabled: super::keymap::EnabledModes,
}

impl MinorModeFacts {
    /// The facts of the selected window `nav` under `overlay`, with the
    /// modes switched on in the focused window's key state.
    pub(super) fn of(nav: &Navigation, overlay: &Overlay, keymap: &Keymap) -> Self {
        Self {
            region: nav
                .selected_view()
                .region_marks()
                .is_some_and(|marks| marks.active()),
            overlay: overlay.key_mode(),
            overlay_hosts: overlay.entry_capabilities().is_some(),
            window: window_minor_mode(nav).filter(|mode| *mode != KeyMode::Tree),
            tree_focused: nav.selected_view().tree_focused(),
            picker: nav
                .primary
                .pick_invocation
                .as_ref()
                .is_none_or(|invocation| !invocation.single())
                && !nav.primary.picker_mode_off,
            card: nav.is_card(),
            buffer: nav.buffer_minor_modes(),
            companion: nav.selected_view().explicit_preview(),
            enabled: keymap.enabled_minor_modes(),
        }
    }
}

/// Who asks for a window's active minor modes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ActiveFor {
    /// Key dispatch: the maps a key searches.
    Keys,
    /// `M-x` and `*help*`: the modes whose commands are listed.
    Commands,
}

/// The one rule for a window's active minor modes, innermost last: the
/// input owners (the overlay, the window's search or entries) with the
/// minibuffer under any that edits text, the picker over its entries, the
/// tree, the buffer-local modes, then the modes the user switched on. `purpose` states the two ways key
/// dispatch differs from the command listing: keys go to an overlay alone,
/// while `M-x` lists a hosting overlay's commands with the window's; and the
/// tree and buffer-local maps take keys only when no input owner does,
/// while their commands are listed whenever they are on (the survey's
/// answers stay in `M-x` while the tree is focused).
pub(super) fn active_minor_modes(facts: &MinorModeFacts, purpose: ActiveFor) -> MinorModes {
    let keys = purpose == ActiveFor::Keys;
    let overlay = facts.overlay.filter(|_| keys || facts.overlay_hosts);
    let window = facts.window.filter(|_| !keys || overlay.is_none());
    let mut modes = MinorModes::default();
    if overlay
        .into_iter()
        .chain(window)
        .any(KeyMode::edits_in_minibuffer)
    {
        modes.push(KeyMode::Minibuffer);
    }
    for owner in [overlay, window].into_iter().flatten() {
        modes.push(owner);
    }
    if facts.picker && modes.contains(&KeyMode::EntrySearch) {
        modes.push(KeyMode::Picker);
    }
    if facts.tree_focused && !(keys && !modes.is_empty()) {
        modes.push(KeyMode::Tree);
    }
    if !(keys && !modes.is_empty()) {
        if facts.card {
            modes.push(KeyMode::Card);
        }
        for mode in facts.buffer.iter() {
            modes.push(mode);
        }
        if facts.companion {
            modes.push(KeyMode::CompanionPreview);
        }
        for mode in facts.enabled.iter() {
            modes.push(mode);
        }
        if facts.region {
            modes.push(KeyMode::Region);
        }
    }
    modes
}

/// A window's active minor modes, innermost last, held inline so the
/// per-key mode setup never allocates.
#[derive(Clone, Copy, Debug)]
pub(super) struct MinorModes {
    /// Slots past `len` are unused.
    modes: [KeyMode; Self::CAPACITY],
    len: usize,
}

impl Default for MinorModes {
    fn default() -> Self {
        Self {
            modes: [KeyMode::Minibuffer; Self::CAPACITY],
            len: 0,
        }
    }
}

impl MinorModes {
    /// Every mode [`active_minor_modes`] can activate at once: the
    /// built-in ones, a buffer's own and every mode a window can switch on.
    const CAPACITY: usize = 8 + 2 * super::keymap::EnabledModes::CAPACITY;

    fn push(&mut self, mode: KeyMode) {
        self.modes[self.len] = mode;
        self.len += 1;
    }

    /// `modes` held inline, if they fit.
    pub(super) fn copied(modes: &[KeyMode]) -> Option<Self> {
        let mut copy = Self::default();
        copy.modes.get_mut(..modes.len())?.copy_from_slice(modes);
        copy.len = modes.len();
        Some(copy)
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

/// A focus transition cancels the old window's prefix even when both
/// windows use identical maps. Selecting it again leaves the prefix intact.
pub(super) fn select_input_window(
    frame: &mut window::Frame,
    target: window::MouseTarget,
    keymap: &mut Keymap,
    input_deadline: &mut Option<frame_state::InputDeadline>,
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
    *input_deadline = None;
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
    /// Passive pointer events and focus changes carry nothing to replay.
    Ignore,
}

/// Command-bearing keys and pointer gestures cancel a prepared revisit.
/// Motion, release and unowned drag carry no command. Paste retains its
/// existing non-cancelling visit behavior, but typeahead still queues it.
pub(super) fn cancels_pending_visit(input: &Event) -> bool {
    match input {
        Event::Key(_) => !ignored_input(input),
        Event::Mouse(mouse) => matches!(
            mouse.kind,
            MouseEventKind::Down(_)
                | MouseEventKind::ScrollUp
                | MouseEventKind::ScrollDown
                | MouseEventKind::ScrollLeft
                | MouseEventKind::ScrollRight
        ),
        _ => false,
    }
}

pub(super) fn typeahead_input(input: &Event) -> TypeaheadInput {
    match input {
        Event::Key(key)
            if key.modifiers.is_empty()
                && key.code == KeyCode::Char('q')
                && cancels_pending_visit(input) =>
        {
            TypeaheadInput::Quit
        }
        Event::Paste(_) => TypeaheadInput::Queue,
        Event::Resize(width, height) => TypeaheadInput::Resize(*width, *height),
        _ if cancels_pending_visit(input) => TypeaheadInput::Queue,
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
    override_exit(keymap, input).is_some()
}

/// The exit command an override key (`M--`, `C-M-g`) runs, with its intent.
pub(super) fn override_exit(
    keymap: &mut Keymap,
    input: &Event,
) -> Option<(ViewCommand, ExitIntent)> {
    let Event::Key(key) = input else {
        return None;
    };
    if key.kind == KeyEventKind::Release {
        return None;
    }
    match keymap.override_command(*key)? {
        ViewCommand::Quit => Some((ViewCommand::Quit, ExitIntent::Quit)),
        ViewCommand::QuitQuietly => Some((ViewCommand::QuitQuietly, ExitIntent::Cancel)),
        _ => None,
    }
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
mod tests;
