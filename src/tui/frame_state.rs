//! Session and frame interaction ownership for the existing terminal loop.
//! Window search and message intents remain on their views; one frame owns
//! presentation, minibuffer dispatch and the echo line composed from those intents.
use super::frame_present::PresentedPointer;
use super::interaction_input::InputEvent;
use super::quit_wait::{self, PendingSave, QuitWait};
use super::*;
#[cfg(any(feature = "ext", test))]
use crate::retirement::Retired;
use crate::{
    event_trace::{self, Context},
    faces,
};

pub(super) use super::frame_echo::FrameEcho;
#[cfg(test)]
use super::frame_echo::draw_minibuffer_prompt;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum InputDeadline {
    Prefix(Instant),
    EdgeScroll(Instant),
}
impl InputDeadline {
    pub(super) fn at(self) -> Instant {
        match self {
            Self::Prefix(at) | Self::EdgeScroll(at) => at,
        }
    }
    #[cfg(test)]
    pub(super) fn edge(self) -> Option<Instant> {
        match self {
            Self::EdgeScroll(at) => Some(at),
            _ => None,
        }
    }
}

pub(super) enum Turn {
    Continue,
    Redraw,
    Exit(crate::pick::Outcome),
}

impl Turn {
    pub(super) fn apply(self, redraw: &mut Repaint) -> Option<crate::pick::Outcome> {
        match self {
            Self::Continue => None,
            Self::Redraw => {
                redraw.request();
                None
            }
            Self::Exit(outcome) => Some(outcome),
        }
    }
}

/// A controller shutdown's answer: end the turn, or let the turn continue
/// when the request changed nothing on screen.
pub(super) enum QuitDecision {
    FallThrough,
    Turn(Turn),
}

pub(super) struct SessionRuntime {
    #[cfg(feature = "ext")]
    pub extensions: Option<commands::guest::GuestCommands>,
    pub registry: std::sync::Arc<keymap::registry::Registry>,
    /// The answer buffer native command bodies write, reused across commands.
    pub command_effects: pere_core::command_effect::NativeAnswer,
    pub editor: super::external::editor::Controller,
    pub openers: super::external::OpenerRequests,
    pub navigation_defaults: std::sync::Arc<crate::resource::NavigationContext>,
    pub navigation: Navigation,
    pub frontend: Option<frontend::Service>,
    pub messages: MessageLog,
    pub file_monitor: file_monitor::FileMonitor,
    pub frame: FrameRuntime,
    /// The session's quit wait for pending saves.
    pub quit_wait: QuitWait,
    /// Where the session writes its result at exit (`--result-file`).
    pub result_file: Option<crate::session_result::ResultFile>,
    /// The session's selections at their current revision, which generated
    /// buffers read through [`SessionRuntime::session_data`].
    pub selection_snapshot: Option<std::sync::Arc<super::selection::SelectionSnapshot>>,
    /// A pick the user left for browsing (`M-p`): its accepting exit returns
    /// the session's selections as the pick's results.
    pub pick_exit: Option<super::pick_invocation::ExitHook>,
}
pub(super) struct FrameRuntime {
    /// Optional owners are admitted in one ordered update, never rediscovered
    /// by a registry scan on an unrelated turn.
    pub optional_dirty: u32,
    pub optional_deadline: Option<Instant>,
    pub selection: window::Frame,
    pub input: FrameInput,
    pub display: FrameDisplay,
    pub echo: FrameEcho,
    pub point_information: super::point_information::Controller,
    pub hover_title: super::hover_title::Controller,
    pub interaction_dump: super::interaction_dump::Controller,
    /// The `M-x` history, read and written on workers.
    pub command_history: super::command_history::CommandHistory,
}

pub(super) enum WakeInput<'a> {
    BeforeSnapshot(&'a InputEvent),
    AfterSnapshot(&'a Event),
}

#[derive(Clone, Copy)]
pub(super) enum HoldReason {
    Waiting,
    InitialLoad,
}

enum HoldEffect {
    None,
    Resize(u16, u16),
    Quit,
}

impl FrameRuntime {
    #[inline]
    pub(super) fn admit_terminal_wake(
        &mut self,
        input: WakeInput<'_>,
        eligible: bool,
        trigger: Trigger,
    ) -> bool {
        if !self
            .input
            .admit_terminal_wake(input, eligible, self.display.surface)
        {
            return false;
        }
        self.optional_dirty |= FALLBACK_RESULTS_DIRTY;
        self.display.timer.input(Instant::now(), trigger);
        true
    }

    #[inline]
    pub(super) fn tick_echo(&mut self, phase: frame_echo::EchoPhase, observed: Instant) {
        if self.echo.tick(phase, observed) {
            let cause = match phase {
                frame_echo::EchoPhase::Pulse => Some("echo-pulse-expired"),
                frame_echo::EchoPhase::Mtime => Some("mtime-notice-fade"),
                frame_echo::EchoPhase::Position => Some("position-notice-fade"),
                frame_echo::EchoPhase::Notice => None,
            };
            if let Some(cause) = cause {
                self.input.animation(observed, cause);
            }
            self.display.redraw.request();
        }
    }
}

pub(super) const SOURCE_DEMAND_DIRTY: u32 = 1 << 0;
pub(super) const SOURCE_RESULTS_DIRTY: u32 = 1 << 1;
pub(super) const CODE_HIGHLIGHT_DIRTY: u32 = 1 << 2;
pub(super) const PREVIEW_READY_DIRTY: u32 = 1 << 3;
// Keep new frame-only names above the existing worker word's low owner bits;
// cold admission reports decode both vocabularies without a separate tag.
pub(super) const MODE_UPDATE_DIRTY: u32 = 1 << 10;
pub(super) const FILE_SUBSCRIPTION_DIRTY: u32 = 1 << 11;
pub(super) const FILE_RESULTS_DIRTY: u32 = 1 << 12;
pub(super) const BACKGROUND_NOTICES_DIRTY: u32 = 1 << 13;
pub(super) const DISK_FAILURE_DIRTY: u32 = 1 << 14;
pub(super) const DISK_CONTEXT_DIRTY: u32 = 1 << 15;
/// Direct readers have a signal envelope rather than named doorbell bits.
pub(super) const FALLBACK_RESULTS_DIRTY: u32 = SOURCE_RESULTS_DIRTY
    | MODE_UPDATE_DIRTY
    | FILE_RESULTS_DIRTY
    | BACKGROUND_NOTICES_DIRTY
    | DISK_FAILURE_DIRTY;
pub(super) fn publication_work(bits: u64, collection_pending: bool) -> u32 {
    if bits == 0 && !collection_pending {
        return 0;
    }
    let mut dirty = 0;
    if bits & wake::TERMINAL_CAUSE != 0 || (bits == 0 && collection_pending) {
        dirty |= FALLBACK_RESULTS_DIRTY;
    }
    if bits & (wake::PANIC_NOTICES | wake::EXTERNAL_NOTICES) != 0 {
        dirty |= BACKGROUND_NOTICES_DIRTY;
    }
    if bits & wake::LOG_RESULTS != 0 {
        dirty |= DISK_FAILURE_DIRTY;
    }
    if bits & wake::FILE_RESULTS != 0 {
        dirty |= FILE_RESULTS_DIRTY;
    }
    if bits & (wake::MODE_RESULTS | wake::CONTROLLER_RESULTS | wake::WORKER_RESULTS) != 0 {
        dirty |= MODE_UPDATE_DIRTY;
    }
    dirty
}

pub(super) const OPTIONAL_WORK_NAMES: &[(u32, &str)] = &[
    (SOURCE_DEMAND_DIRTY, "source demand"),
    (SOURCE_RESULTS_DIRTY, "source results"),
    (CODE_HIGHLIGHT_DIRTY, "code highlighting"),
    (PREVIEW_READY_DIRTY, "preview readiness"),
    (MODE_UPDATE_DIRTY, "mode updates"),
    (FILE_SUBSCRIPTION_DIRTY, "file subscriptions"),
    (FILE_RESULTS_DIRTY, "file observations"),
    (BACKGROUND_NOTICES_DIRTY, "background notices"),
    (DISK_FAILURE_DIRTY, "disk log failures"),
    (DISK_CONTEXT_DIRTY, "disk log context"),
];
pub(super) struct SuspendedMenu {
    pub overlay: Overlay,
    pub owner: super::keymap::CommandOwner,
    pub help: bool,
}

pub(super) struct FrameInput {
    pub suspended_menu: Option<SuspendedMenu>,
    pub overlay: Overlay,
    /// An `M-.` search still running before its picker shows; a unique
    /// result is followed without the picker drawing.
    pub xref_pending: Option<super::XrefPicker>,
    pub keymap: Keymap,
    pub(super) last_admitted_command: Option<ViewCommand>,
    pub(super) snapshot_refresh_pending: bool,
    pub input_deadline: Option<InputDeadline>,
    pub which_key_visible: bool,
    pub typeahead: VecDeque<InputEvent>,
    pub deferred_event: Option<InputEvent>,
    pub interaction_timing: interaction_timing::Tracker,
    /// A press that selected another window, resumed once that window's
    /// frame is presented. A proved link carries its old target and owner.
    pub replay_after_present: Option<ReplayAfterPresent>,
    /// A window change given while a file opens, a return is prepared or the
    /// selected window's stage is pending waits for it to land in the window
    /// that asked for it; later input waits behind it in `typeahead`.
    pub window_wait: Option<WindowWait>,
    /// One resolved continuation, optionally paired with its original event.
    /// An unkeyed operation is ready without fabricating terminal input.
    pub deferred_command: Option<ViewCommand>,
    /// Translation belongs to this resolution or exact deferred command.
    pub shift_translated: bool,
    pub deferred_shift_translation: Option<(ViewCommand, bool)>,
    pub pending_search_command: Option<PendingSearchCommand>,
    pub pending_search_commands: VecDeque<PendingSearchCommand>,
    pub executing_search_command: Option<SearchCommandOwner>,
    pub pending_cursor: Option<super::cursor_dispatch::Pending>,
    pub cursor_publication: super::frame_present::CursorPublicationState,
    pub current_cursor_publication: Option<super::interaction_input::CursorPublication>,
    pub burst: usize,
    pub wheel_ramp: WheelRamp,
    pub wheel_window: Option<window::MouseTarget>,
    pub page_ramp: PageRamp,
    /// A row, column or companion boundary drag in progress.
    pub drag: Option<FrameDrag>,
    pub clicks: ClickCounter,
    pub body_pointer: Option<(MouseEvent, motion::VisualPoint)>,
    pub body_event: Option<MouseEvent>,
    pub body_link: Option<BodyLink>,
    pub released_link: Option<(BodyLink, Option<Context>)>,
    pub replay_link_mouse: Option<MouseEvent>,
    /// The window or companion boundary under the pointer.
    pub divider_hover: Option<window::MouseTarget>,
    /// The window other than the selected one whose link the pointer
    /// hovers; the echo area shows that link's target.
    pub hover_window: Option<window::WindowId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SearchCommandOwner {
    pub runtime: super::buffer_store::RuntimeId,
    pub window: window::WindowRef,
    pub generation: u64,
}

pub(super) struct PendingSearchCommand {
    owner: SearchCommandOwner,
    command: ViewCommand,
    event: Option<InputEvent>,
    named: bool,
    released: bool,
    shift_translated: bool,
    continuation: Option<crate::event_trace::EventId>,
}

impl FrameInput {
    /// The wheel is over `target` (`None` for frame rows). A wheel run and
    /// its ramp belong to one target: ticks over another window or pane
    /// start a new run and end the previous one's tail, so a burst crossing
    /// a window border scrolls each window by its own ticks (C675).
    pub(super) fn wheel_target(
        &mut self,
        target: Option<window::MouseTarget>,
        pace: &mut super::input_pace::InputPace,
    ) {
        if self.wheel_window != target {
            self.wheel_ramp = WheelRamp::default();
            self.wheel_window = target;
            pace.end_run();
        }
    }

    /// The scroll amount of `count` wheel ticks in `direction` over
    /// `target`, the one ramp step for the selected and every other window.
    pub(super) fn wheel_amount(
        &mut self,
        target: Option<window::MouseTarget>,
        pace: &mut super::input_pace::InputPace,
        direction: isize,
        count: usize,
        now: Instant,
    ) -> isize {
        self.wheel_target(target, pace);
        self.wheel_ramp.push(pace, direction, count, now)
    }

    fn admit_terminal_wake(
        &mut self,
        input: WakeInput<'_>,
        eligible: bool,
        size: ScreenSize,
    ) -> bool {
        let is_wake = match &input {
            WakeInput::BeforeSnapshot(input) => {
                eligible && key_input::is_wake(&input.event, size.width, size.height)
            }
            WakeInput::AfterSnapshot(event) => {
                key_input::is_wake(event, size.width, size.height) && eligible
            }
        };
        if !is_wake {
            return false;
        }
        match input {
            WakeInput::BeforeSnapshot(input) => self.interaction_timing.forget_input(input),
            WakeInput::AfterSnapshot(_) => self.interaction_timing.forget_current(),
        }
        true
    }

    /// Keep already observed input behind an explicitly requested snapshot.
    /// The existing frame typeahead owns both order and ingress authority.
    pub(super) fn input_after_snapshot(&mut self, input: InputEvent) -> Option<InputEvent> {
        if !self.snapshot_refresh_pending {
            return Some(input);
        }
        if super::input_orchestration::cancels_pending_open(&input.event)
            || super::input_orchestration::override_quits(&mut self.keymap, &input.event)
        {
            self.snapshot_refresh_pending = false;
            self.interaction_timing.cancel_snapshot();
            if self.deferred_command == Some(ViewCommand::InteractionStats) {
                self.deferred_command = None;
            }
            self.cancel_typeahead(interaction_statistics::Outcome::Cancelled);
            return Some(input);
        }
        match super::input_orchestration::typeahead_input(&input.event) {
            super::input_orchestration::TypeaheadInput::Queue
            | super::input_orchestration::TypeaheadInput::Quit => {
                self.interaction_timing.observe(&input);
                if self.typeahead.len() < MAX_TYPEAHEAD {
                    self.typeahead.push_back(input);
                } else {
                    self.interaction_timing.discard(
                        input,
                        super::interaction_statistics::Outcome::InputDropped,
                        Instant::now(),
                    );
                }
                None
            }
            super::input_orchestration::TypeaheadInput::Ignore => {
                self.interaction_timing.forget_input(&input);
                None
            }
            super::input_orchestration::TypeaheadInput::Resize(..) => Some(input),
        }
    }

    fn hold_or_drop(&mut self, input: Event, reason: HoldReason) -> HoldEffect {
        match typeahead_input(&input) {
            TypeaheadInput::Quit if matches!(reason, HoldReason::InitialLoad) => HoldEffect::Quit,
            TypeaheadInput::Quit | TypeaheadInput::Queue => {
                if self.typeahead.len() < MAX_TYPEAHEAD {
                    let held = self.retain_input(input);
                    self.typeahead.push_back(held);
                } else {
                    self.interaction_timing
                        .cancel_current(InteractionOutcome::InputDropped, Instant::now());
                }
                HoldEffect::None
            }
            TypeaheadInput::Resize(width, height) => HoldEffect::Resize(width, height),
            TypeaheadInput::Ignore => {
                self.interaction_timing
                    .cancel_current(InteractionOutcome::NoChange, Instant::now());
                HoldEffect::None
            }
        }
    }

    /// Command identity, rather than raw keys or timers, owns repeat sequences.
    pub(super) fn admit_command(
        &mut self,
        command: ViewCommand,
        path: Option<&Path>,
        pointer_mode: Option<&'static pere_core::mode::MajorMode>,
    ) -> bool {
        Self::admit_command_to(
            &mut self.last_admitted_command,
            &mut self.interaction_timing,
            command,
            path,
            pointer_mode,
        )
    }

    /// Split field borrowing keeps an overlay's owner borrowed during admission.
    pub(super) fn admit_command_to(
        previous: &mut Option<ViewCommand>,
        timing: &mut interaction_timing::Tracker,
        command: ViewCommand,
        path: Option<&Path>,
        pointer_mode: Option<&'static pere_core::mode::MajorMode>,
    ) -> bool {
        if super::interaction_context::is_statistics_command(command.identity()) {
            timing.exclude_statistics_command();
        }
        let repeated = *previous == Some(command);
        *previous = Some(command);
        if let (Some(mode), Some(path)) = (pointer_mode, path) {
            super::pointer_context::owner(mode, path);
        }
        super::interaction_context::command_at(command, path);
        repeated
    }

    pub(super) fn hold_search_command(
        &mut self,
        owner: SearchCommandOwner,
        command: ViewCommand,
        event: Event,
        named: bool,
    ) {
        if self
            .pending_search_command
            .as_ref()
            .is_some_and(|held| held.owner != owner)
        {
            self.cancel_search_commands();
        }
        let context = self.interaction_timing.current_context();
        let event = self.retain_input(event);
        let continuation = event
            .stamp
            .is_none()
            .then_some(context)
            .flatten()
            .map(|context| context.event_id);
        let held = PendingSearchCommand {
            owner,
            command,
            event: Some(event),
            named,
            released: false,
            shift_translated: self.shift_translated,
            continuation,
        };
        if self.pending_search_commands.len() + usize::from(self.pending_search_command.is_some())
            >= MAX_TYPEAHEAD
        {
            self.discard_search_command(held, interaction_statistics::Outcome::InputDropped);
        } else if self.pending_search_command.is_none() {
            self.pending_search_command = Some(held);
        } else {
            self.pending_search_commands.push_back(held);
        }
    }

    fn discard_search_command(
        &mut self,
        mut held: PendingSearchCommand,
        outcome: interaction_statistics::Outcome,
    ) {
        if held.released && self.deferred_command == Some(held.command) {
            self.deferred_command = None;
            self.deferred_shift_translation = None;
            if held.event.is_none() {
                held.event = self.deferred_event.take();
            }
        }
        if let Some(id) = held.continuation {
            self.interaction_timing
                .complete_event(id, outcome, Instant::now());
        } else if let Some(event) = held.event {
            self.interaction_timing
                .discard(event, outcome, Instant::now());
        }
    }

    fn cancel_search_commands(&mut self) {
        if let Some(held) = self.pending_search_command.take() {
            self.discard_search_command(held, interaction_statistics::Outcome::Cancelled);
        }
        while let Some(held) = self.pending_search_commands.pop_front() {
            self.discard_search_command(held, interaction_statistics::Outcome::Cancelled);
        }
    }

    fn take_released_search_command(
        &mut self,
        command: ViewCommand,
    ) -> Option<PendingSearchCommand> {
        if !self
            .pending_search_command
            .as_ref()
            .is_some_and(|held| held.released && held.command == command)
        {
            return None;
        }
        let held = self.pending_search_command.take().unwrap();
        self.executing_search_command = Some(held.owner);
        self.pending_search_command = self.pending_search_commands.pop_front();
        Some(held)
    }

    /// Only completion of the held head may carry ordered tail intents across
    /// a work-generation change. An independent edit never enters this path.
    pub(super) fn finish_search_command(&mut self, current: Option<SearchCommandOwner>) {
        let Some(executed) = self.executing_search_command.take() else {
            return;
        };
        let Some(current) = current
            .filter(|owner| owner.runtime == executed.runtime && owner.window == executed.window)
        else {
            self.cancel_search_commands();
            return;
        };
        if let Some(held) = self
            .pending_search_command
            .as_mut()
            .filter(|held| held.owner == executed)
        {
            held.owner = current;
        }
        for held in &mut self.pending_search_commands {
            if held.owner == executed {
                held.owner = current;
            }
        }
    }

    /// A held command is not deferred input until its exact search is ready.
    /// Query editing and cancellation continue to use ordinary terminal input.
    pub(super) fn release_search_command(
        &mut self,
        owner: Option<SearchCommandOwner>,
        ready: bool,
    ) -> bool {
        let Some(held) = self.pending_search_command.as_ref() else {
            return false;
        };
        if owner != Some(held.owner) {
            self.cancel_search_commands();
            return false;
        }
        if !ready || self.has_deferred_input() || !self.typeahead.is_empty() {
            return false;
        }
        let held = self.pending_search_command.as_mut().unwrap();
        self.deferred_command = Some(held.command);
        self.deferred_shift_translation = Some((held.command, held.shift_translated));
        held.released = true;
        if !held.named {
            self.deferred_event = held.event.take();
        }
        true
    }
    /// Take the physical event's immutable admission before telemetry unwraps it.
    /// Queueing may return this exact permit to its envelope before execution.
    pub(super) fn admit_input(&mut self, event: &mut InputEvent) {
        self.current_cursor_publication = event.take_cursor_publication();
        if self.current_cursor_publication.is_some() {
            self.cursor_publication.independent();
        }
    }

    pub(super) fn admit_controller(&mut self) {
        self.current_cursor_publication =
            Some(super::interaction_input::CursorPublication::controller());
        self.cursor_publication.independent();
    }

    pub(super) fn retain_input(&mut self, event: Event) -> InputEvent {
        super::interaction_context::disposition(
            crate::event_trace::InputDispositionKind::Deferred,
            Some("retained-input"),
        );
        let mut retained = self.interaction_timing.retain(event);
        if let Some(permit) = self.current_cursor_publication.take() {
            retained.restore_cursor_publication(permit);
        }
        retained
    }

    /// A named deadline is an independent observation, never another cursor
    /// continuation. Pending cursor authority survives concurrent timers.
    pub(super) fn timer(&mut self, due: Instant, reason: &'static str) {
        self.cursor_publication.independent();
        self.interaction_timing.timer(due, reason);
    }

    pub(super) fn animation(&mut self, due: Instant, reason: &'static str) {
        self.cursor_publication.independent();
        self.interaction_timing.animation(due, reason);
    }

    /// Deferred intent may be a named operation without a physical input event.
    /// Both forms must run before held input or a new terminal read.
    pub(super) fn has_deferred_input(&self) -> bool {
        self.deferred_event.is_some() || self.deferred_command.is_some()
    }

    /// Select and consume the next admitted input using the existing slots.
    /// A resize is supplied only when no early event is ready, and it leaves
    /// a deferred command and its paired event intact for the next turn.
    pub(super) fn take_input(
        &mut self,
        early: Option<(InputEvent, bool)>,
        resize: Option<Event>,
    ) -> super::input_orchestration::InputChoice {
        let from_deferred = early
            .as_ref()
            .map_or(self.deferred_event.is_some(), |(_, deferred)| *deferred);
        if let Some(event) = resize {
            debug_assert!(early.is_none());
            return super::input_orchestration::InputChoice::Event {
                event: InputEvent::observed(
                    event,
                    super::interaction_statistics::Kind::Resize,
                    Instant::now(),
                ),
                from_deferred,
            };
        }
        if let Some((event, from_deferred)) = early {
            return super::input_orchestration::InputChoice::Event {
                event,
                from_deferred,
            };
        }
        if let Some(command) = self.take_unkeyed_command() {
            return super::input_orchestration::InputChoice::Named(command);
        }
        if let Some(event) = self.deferred_event.take() {
            return super::input_orchestration::InputChoice::Event {
                event,
                from_deferred: true,
            };
        }
        super::input_orchestration::InputChoice::ReadTerminal
    }

    /// Whether an event must wait behind earlier queued input: one read
    /// from the terminal while typeahead still holds older events. Queued
    /// events are released one per turn, so a fresh read can arrive between
    /// two releases; handling it then would run it ahead of the older keys.
    pub(super) fn behind_typeahead(&self, from_deferred: bool) -> bool {
        !from_deferred && !self.typeahead.is_empty()
    }

    /// Release one queued event only after the caller's readiness barriers
    /// have cleared and no earlier deferred intent still owns the turn.
    pub(super) fn release_typeahead_if(&mut self, ready: bool) -> bool {
        if ready
            && !self.has_deferred_input()
            && let Some(event) = self.typeahead.pop_front()
        {
            self.deferred_event = Some(event);
            return true;
        }
        false
    }

    /// Deferred input wins over a new terminal read. An unkeyed command is
    /// dispatched by `take_input`; while it is pending, do not poll at all.
    pub(super) fn poll_input(
        &mut self,
        timeout: Duration,
        mut poll: impl FnMut(Duration) -> io::Result<bool>,
        mut read: impl FnMut() -> io::Result<InputEvent>,
    ) -> io::Result<Option<(InputEvent, bool)>> {
        if let Some(event) = self.deferred_event.take() {
            return Ok(Some((event, true)));
        }
        if self.has_deferred_input() || !poll(timeout)? {
            return Ok(None);
        }
        let event = read()?;
        self.interaction_timing.observe(&event);
        Ok(Some((event, false)))
    }

    pub(super) fn take_unkeyed_command(&mut self) -> Option<ViewCommand> {
        self.shift_translated = false;
        if self.deferred_event.is_none() {
            let command = self.deferred_command.take()?;
            self.deferred_shift_translation = None;
            if let Some(mut held) = self.take_released_search_command(command) {
                if let Some(mut event) = held.event.take() {
                    self.admit_input(&mut event);
                    if event.stamp.is_some() {
                        self.interaction_timing.enter(event, Instant::now());
                    } else if let Some(id) = held.continuation {
                        self.interaction_timing.continue_event(id);
                    }
                } else if let Some(id) = held.continuation {
                    self.interaction_timing.continue_event(id);
                }
            }
            Some(command)
        } else {
            None
        }
    }

    /// A command belongs to its deferred event, never to terminal input that
    /// arrived first while the frame was waiting for drawing or readiness.
    pub(super) fn resolve_key(&mut self, key: KeyEvent, from_deferred: bool) -> KeyResolution {
        let command = from_deferred
            .then(|| self.deferred_command.take())
            .flatten();
        if let Some(command) = command {
            self.take_released_search_command(command);
        }
        if let Some(command) = command {
            self.shift_translated = self
                .deferred_shift_translation
                .take()
                .filter(|(owner, _)| *owner == command)
                .is_some_and(|(_, translated)| translated);
            KeyResolution::Command(command)
        } else {
            let resolution = self.keymap.feed(key);
            self.shift_translated = self.keymap.shift_translated();
            super::interaction_context::resolved_keymap(&self.keymap);
            super::interaction_context::key_resolution(resolution);
            resolution
        }
    }

    /// Only intentional interaction interrupts a queued open. Key releases,
    /// hover and geometry changes preserve the user's accepted request.
    pub(super) fn interrupt_acceptance(&mut self, event: &Event, from_deferred: bool) -> bool {
        let actionable = match event {
            Event::Key(key) => key.kind != KeyEventKind::Release && key.code != KeyCode::Null,
            Event::Mouse(mouse) => matches!(
                mouse.kind,
                MouseEventKind::Down(_)
                    | MouseEventKind::Drag(_)
                    | MouseEventKind::ScrollUp
                    | MouseEventKind::ScrollDown
            ),
            _ => false,
        };
        if !from_deferred && actionable {
            self.cancel_deferred(ViewCommand::MenuAccept);
            true
        } else {
            false
        }
    }

    pub(super) fn cancel_typeahead(&mut self, outcome: interaction_statistics::Outcome) {
        let now = Instant::now();
        for event in self.typeahead.drain(..) {
            self.interaction_timing.discard(event, outcome, now);
        }
    }

    pub(super) fn cancel_deferred(&mut self, command: ViewCommand) {
        if self.deferred_command == Some(command) {
            self.deferred_command = None;
            self.deferred_shift_translation = None;
            if let Some(event) = self.deferred_event.take() {
                self.interaction_timing.discard(
                    event,
                    interaction_statistics::Outcome::Cancelled,
                    Instant::now(),
                );
            }
            self.interaction_timing
                .cancel_pending(interaction_statistics::Outcome::Cancelled, Instant::now());
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct ClickOwner {
    pub target: window::MouseTarget,
    pub runtime: Option<super::buffer_store::RuntimeId>,
}

/// Timing and count only; each tree retains its own first-row payload.
#[derive(Default)]
pub(super) struct ClickCounter {
    last: Option<((usize, usize), Instant, u8, ClickOwner)>,
}
impl ClickCounter {
    pub(super) fn press(&mut self, cell: (usize, usize), now: Instant, owner: ClickOwner) -> u8 {
        let count = self
            .last
            .filter(|&(previous, at, _, target)| {
                previous == cell
                    && target == owner
                    && now.saturating_duration_since(at) <= Duration::from_millis(400)
            })
            .map_or(1, |(_, _, count, _)| count.saturating_add(1));
        self.last = Some((cell, now, count, owner));
        count
    }
}

/// Frame-owned pointer capture, shared by all drag targets.
// One bounded record per frame avoids allocating capture storage on each press.
#[allow(clippy::large_enum_variant)]
pub(super) enum FrameDrag {
    Divider(DividerDrag),
    Region(RegionDrag),
}
impl FrameDrag {
    pub(super) fn divider(&self) -> Option<&DividerDrag> {
        match self {
            Self::Divider(drag) => Some(drag),
            Self::Region(_) => None,
        }
    }
    fn divider_mut(&mut self) -> Option<&mut DividerDrag> {
        match self {
            Self::Divider(drag) => Some(drag),
            Self::Region(_) => None,
        }
    }
}

pub(super) struct BodyLink {
    pub link: buffer::SelectedLink,
    pub command: ViewCommand,
    pub mouse: MouseEvent,
    pub body: Option<window::InputRegion>,
}

pub(super) struct RegionDrag {
    origin: motion::VisualPoint,
    runtime: Option<buffer_store::RuntimeId>,
    link: Option<BodyLink>,
    anchor: Option<Mark>,
    pressed: (u16, u16),
    latest: Option<(u16, u16)>,
    pointer: (u16, u16),
    reveal_pending: bool,
    release_context: Option<Context>,
    moved: bool,
    released: bool,
    selecting: bool,
}

const REGION_SCROLL_INTERVAL: Duration = Duration::from_millis(50);
impl RegionDrag {
    fn witness(
        &self,
        navigation: &Navigation,
        layout: window::FrameLayout,
    ) -> Option<cell_map::Witness> {
        let current = navigation.position_witness(layout)?;
        (navigation
            .displayed_identity
            .as_ref()
            .and_then(|id| id.runtime())
            == self.runtime
            && self.origin.content_row(&current).is_some())
        .then_some(current)
    }
    fn edge_direction(&self, body: canvas::Rect, height: usize) -> Option<bool> {
        if body.height == 0 {
            return None;
        }
        let row = self.pointer.1 as usize;
        if row < body.y || body.y == 0 && row == 0 {
            Some(false)
        } else if row >= body.y.saturating_add(body.height)
            || row == height.saturating_sub(1)
                && row == body.y.saturating_add(body.height).saturating_sub(1)
        {
            Some(true)
        } else {
            None
        }
    }
}

/// The boundary being dragged and its latest axis coordinate, which the
/// frame applies at most once per drawn frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct DividerDrag {
    pub line: window::MouseTarget,
    pub position: Option<usize>,
}
/// A frame must not present its provisional buffer while its initial resource
/// is still being admitted. The buffer ID proves replacement, independently
/// of provider names, paths and major modes.
#[derive(Default)]
pub(super) struct InitialResource {
    origin: Option<super::buffer_store::BufferId>,
    initialize_due: Option<Instant>,
}

impl InitialResource {
    pub(super) fn waiting(origin: super::buffer_store::BufferId, now: Instant) -> Self {
        Self {
            origin: Some(origin),
            initialize_due: Some(now + Duration::from_secs(10)),
        }
    }

    pub(super) fn pending(&self) -> bool {
        self.origin.is_some()
    }

    pub(super) fn initialized(&mut self) {
        self.initialize_due = None;
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        self.initialize_due
    }

    pub(super) fn observe(&mut self, selected: Option<super::buffer_store::BufferId>) {
        if selected.is_some() && self.origin.is_some() && selected != self.origin {
            *self = Self::default();
        }
    }
}

/// One frame-owned redraw request and its presentation generation.
#[derive(Clone, Copy)]
pub(super) struct Repaint {
    pending: bool,
    generation: Option<u64>,
}
impl Default for Repaint {
    fn default() -> Self {
        Self {
            pending: false,
            generation: Some(0),
        }
    }
}
impl Repaint {
    pub(super) fn request(&mut self) {
        self.pending = true;
        self.generation = self
            .generation
            .and_then(|generation| generation.checked_add(1));
    }
    pub(super) fn clear(&mut self) {
        self.pending = false;
    }
    pub(super) fn set(&mut self, pending: bool) {
        if pending {
            self.request();
        } else {
            self.clear();
        }
    }
    pub(super) fn pending(&self) -> bool {
        self.pending
    }
    pub(super) fn generation(&self) -> Option<u64> {
        self.generation
    }
}
impl std::ops::BitOrAssign<bool> for Repaint {
    fn bitor_assign(&mut self, requested: bool) {
        if requested {
            self.request();
        }
    }
}

pub(super) struct FrameDisplay {
    pub initial_resource: InitialResource,
    /// When a visible window first needed styling. The frame publishes all
    /// visible windows together, so they share one hold clock.
    pub styling_hold_since: Option<Instant>,
    /// The terminal: the frame's whole surface.
    pub surface: ScreenSize,
    /// The selected window's allocation, which every view sizing reads.
    pub requested: ScreenSize,
    /// Rows the frame's minibuffer wants beyond its first while its input
    /// wraps, capped at a quarter of the frame, and how many of them the
    /// windows above could give up (C1149). The frame owns them; views see
    /// only the shorter allocation they are fitted to.
    pub minibuffer_extra: usize,
    pub minibuffer_applied: usize,
    /// The visible windows' columns and the dividers between them, reused.
    pub leaves: Vec<(window::WindowId, canvas::Rect)>,
    pub dividers: Vec<canvas::Rect>,
    pub layout_stack: Vec<(usize, canvas::Rect)>,
    /// The other visible windows' layouts as last presented, for routing.
    pub others: Vec<window::FrameLayout>,
    /// Content authority for parked windows from the last successful paint.
    pub accepted_parked: Vec<(super::buffer_store::RuntimeId, super::cell_map::Witness)>,
    pub presented: window::FrameLayout,
    pub prefix_menu: super::which_key::Menu,
    pub canvas: Canvas,
    pub presenter: ScreenPresenter,
    /// Start of the last successfully presented frame that changed the
    /// terminal, including canvas work: the frame pacing anchor.
    pub last_frame: Option<Instant>,
    pub frame_rate: super::frame_rate::FrameRate,
    pub timer: FrameTimer,
    pub redraw: Repaint,
    /// A divider drag moved the windows and one still waits for rows laid
    /// out for its new width: frames show its old rows, clipped into its new
    /// rectangle in their own faces, instead of being held (window plan,
    /// decision-drag-ghost).
    pub ghost: bool,
}
/// The target of the link the pointer hovers in a window other than the
/// selected one, which the echo area shows as for the selected window.
pub(super) fn other_hover_echo<'a>(
    navigation: &'a Navigation,
    frame: &FrameRuntime,
) -> Option<&'a str> {
    let window = frame.input.hover_window?;
    navigation
        .parked_view(window::WindowRef {
            frame: frame.selection.id(),
            window,
        })
        .and_then(navigation::Buffer::link_hover_echo)
}

/// Mouse input over a window other than the selected one.
pub(super) enum OtherWindowInput {
    /// The pointer is over the selected window or a frame row.
    NotOther,
    /// Handled there (the wheel scrolled it) or ignored (hover, a menu open).
    Consumed,
    /// A press selected that window; it is replayed after the next frame.
    Selected,
}

/// A window change held until a pending open lands.
#[derive(Debug)]
pub(super) enum WindowWait {
    Command(ViewCommand, Option<KeyEvent>),
    Press(Event),
    Link(AcceptedLinkPress),
    BodyFrame,
}

pub(super) enum ReplayAfterPresent {
    Drag,
    Press(Event),
    Link(AcceptedLinkPress),
}

pub(super) struct AcceptedLinkPress {
    mouse: MouseEvent,
    origin: window::WindowRef,
    runtime: super::buffer_store::RuntimeId,
    witness: super::cell_map::Witness,
    link: buffer::SelectedLink,
}

impl std::fmt::Debug for AcceptedLinkPress {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AcceptedLinkPress")
            .finish_non_exhaustive()
    }
}

/// What a window command asks of the event loop afterwards.
#[derive(Debug, Eq, PartialEq)]
pub(super) enum WindowChange {
    /// Nothing changed; the echo area may say why.
    None,
    /// The selected window's allocation or view changed: replay a resize of
    /// the frame so the one resize path fits it.
    Refit,
}

pub(super) enum ScreenChange {
    Resize,
    Refresh,
    Focus,
    Layout,
}

#[cfg(test)]
impl ScreenChange {
    pub(super) fn name(&self) -> &'static str {
        match self {
            Self::Resize => "resize",
            Self::Refresh => "refresh",
            Self::Focus => "focus",
            Self::Layout => "layout",
        }
    }
}

impl FrameDisplay {
    /// The frame surface less the rows the wrapped minibuffer took, for an
    /// overlay that lays itself out on the whole frame.
    pub(super) fn minibuffer_surface(&self) -> ScreenSize {
        ScreenSize {
            width: self.surface.width,
            height: self.surface.height.saturating_sub(self.minibuffer_applied),
        }
    }
    pub(super) fn screen_changed(&mut self, change: ScreenChange) {
        match change {
            ScreenChange::Resize | ScreenChange::Refresh => self.presenter.invalidate(),
            ScreenChange::Focus => self.presenter.focus_gained(&self.canvas),
            ScreenChange::Layout => {}
        }
        self.canvas.positions.failed();
    }

    pub(super) fn restart_cadence(&mut self) {
        self.last_frame = None;
    }

    /// A resize of the frame to its own size, replayed so the one resize path
    /// fits the selected window to a changed allocation.
    pub(super) fn refit_event(&self) -> Event {
        Event::Resize(self.surface.width as u16, self.surface.height as u16)
    }
}

/// Styling demand for the exact windows in this frame's current allocation.
/// Each owner is polled even when an earlier window still waits.
struct VisibleStyledRows<'a> {
    navigation: &'a mut Navigation,
    leaves: &'a [(window::WindowId, canvas::Rect)],
    frame: window::FrameId,
    selected: window::WindowId,
}

impl buffer::StyledRows for VisibleStyledRows<'_> {
    fn row_readiness(&mut self) -> buffer::RowReadiness {
        let mut readiness = match self.navigation.source_view.as_mut() {
            Some(view) => buffer::StyledRows::row_readiness(view),
            None => buffer::RowReadiness {
                styled: buffer::StyledRows::visible_rows_styled(&mut self.navigation.app),
                geometry_pending: self.navigation.app.reflow_pending(),
            },
        };
        for (id, _) in self.leaves {
            if *id == self.selected {
                continue;
            }
            let reference = window::WindowRef {
                frame: self.frame,
                window: *id,
            };
            if let Ok(peer) = self.navigation.attached_window_mut(reference) {
                let styled = buffer::StyledRows::visible_rows_styled(peer.view.view_mut());
                readiness.combine(buffer::RowReadiness {
                    styled,
                    // Buffer owns staged geometry and preview holds that its
                    // inner document's StyledRows capability cannot observe.
                    geometry_pending: peer.view.geometry_pending(),
                });
            }
        }
        readiness
    }

    fn visible_rows_styled(&mut self) -> bool {
        self.row_readiness().styled
    }
}

fn hold_visible_styling(
    navigation: &mut Navigation,
    leaves: &[(window::WindowId, canvas::Rect)],
    selected: window::WindowRef,
    overlay: &Overlay,
    since: &mut Option<Instant>,
    now: Instant,
) -> bool {
    if matches!(overlay, Overlay::FileInfo(_) | Overlay::Zoxide(_)) {
        return false;
    }
    let mut visible = VisibleStyledRows {
        navigation,
        leaves,
        frame: selected.frame,
        selected: selected.window,
    };
    buffer::hold_for_styling(&mut visible, since, now)
}

/// Single-window styling fixture through the frame's production policy.
#[cfg(test)]
pub(super) fn hold_window_frame(
    navigation: &mut Navigation,
    overlay: &Overlay,
    since: &mut Option<Instant>,
    now: Instant,
) -> bool {
    let selected = navigation.selected_window_ref();
    hold_visible_styling(navigation, &[], selected, overlay, since, now)
}

impl SessionRuntime {
    /// Publish only registration data on the UI thread. Existing buffers,
    /// pickers and worker requests retain their captured immutable catalogs.
    #[cfg(any(feature = "ext", test))]
    #[allow(dead_code)] // Live activation awaits the user's decision on C1115.
    pub(in crate::tui) fn publish_registration(
        &mut self,
        registration: keymap::registry::Registration,
    ) -> Result<(), String> {
        if !registration.expects(&self.registry)
            || !registration.expects(self.frame.input.keymap.registry())
            || !registration.expects(&self.navigation.registry)
        {
            return Err(
                "Extension registration snapshot is obsolete or belongs to another session".into(),
            );
        }
        let registry = registration.registry().clone();
        let keymap = self.frame.input.keymap.publish_registration(registration);
        let session = std::mem::replace(&mut self.registry, registry.clone());
        let navigation = std::mem::replace(&mut self.navigation.registry, registry);
        // Move every displaced owner before submitting retirement. Retiring a
        // clone could race the remaining UI-side final Arc release.
        drop(Retired::new((keymap, session, navigation)));
        Ok(())
    }

    /// The single early open-result boundary can recapture live generator inputs.
    pub(super) fn recapture_generated_open(&mut self) {
        if !self.navigation.generated_recapture_needed() {
            return;
        }
        let (session, nav, _, _) = self.session_data();
        nav.recapture_generated(&session);
    }

    /// Reuse the file picker's normal target selection at the frame boundary.
    pub(super) fn refresh_generated_preview(&mut self) {
        let stale = self
            .frame
            .input
            .overlay
            .preview_mut()
            .is_some_and(|preview| preview.generated_obsolete());
        if stale {
            let (session, nav, overlay, _) = self.session_data();
            if let Overlay::FilePicker(picker) = overlay {
                picker.preview.recapture_generated(nav, &session);
            }
        }
    }

    pub(super) fn session_data(
        &mut self,
    ) -> (
        crate::mode::SessionData<'_>,
        &mut Navigation,
        &mut Overlay,
        &mut FrameDisplay,
    ) {
        // One reference count while the collection is unchanged.
        let snapshot = self.navigation.selections.snapshot();
        if !self
            .selection_snapshot
            .as_ref()
            .is_some_and(|shown| std::sync::Arc::ptr_eq(shown, &snapshot))
        {
            self.selection_snapshot = Some(snapshot);
        }
        let data = crate::mode::SessionData {
            navigation: Some(&self.navigation_defaults),
            selections: self.selection_snapshot.as_ref(),
            interaction_statistics: self
                .frame
                .input
                .interaction_timing
                .snapshot
                .as_ref()
                .map(|snapshot| (snapshot.version, &snapshot.projection)),
            statistics_generation: Some(&self.frame.input.interaction_timing.statistics_generation),
            log: &self.messages,
            keymap: &self.frame.input.keymap,
            hosted_help: self
                .frame
                .input
                .suspended_menu
                .as_ref()
                .map(|menu| &menu.overlay as &dyn crate::mode::HostedHelp),
            hosted_pick_invocation: self.navigation.primary.pick_invocation.is_some(),
            mode: self.navigation.major_mode(),
        };
        (
            data,
            &mut self.navigation,
            &mut self.frame.input.overlay,
            &mut self.frame.display,
        )
    }

    /// End the session on the user's request with `intent`, or redraw while
    /// a pending save holds the quit.
    pub(super) fn request_user_quit(&mut self, intent: ExitIntent, now: Instant) -> Turn {
        self.request_exit(crate::pick::Outcome::Cancelled, intent, now)
    }
    /// End the session with `outcome` (a standalone pick's result, or a
    /// cancelled quit) and `intent` once no save is pending; redraw while one
    /// holds it. Every exit request passes here, so the quit wait keeps the
    /// intent of the exit it grants ([`QuitWait::exit_intent`]).
    pub(super) fn request_exit(
        &mut self,
        outcome: crate::pick::Outcome,
        intent: ExitIntent,
        now: Instant,
    ) -> Turn {
        if let Some(hook) = self.pick_exit.as_mut() {
            let members = if intent == ExitIntent::Cancel {
                Vec::new()
            } else if self.navigation.selections.members().is_empty() {
                super::session_result::implicit_candidate(&self.navigation, intent)
                    .map(|(candidate, _)| candidate)
                    .into_iter()
                    .collect()
            } else {
                self.navigation.selections.members().to_vec()
            };
            hook.exit_requested(members);
        }
        let step = self.quit_step(|wait, savers| wait.request(savers, now, outcome, intent));
        step.map_or(Turn::Redraw, Turn::Exit)
    }
    pub(super) fn request_external_quit(&mut self, now: Instant) -> QuitDecision {
        let before = self.quit_wait.deadline();
        match self.quit_step(|wait, savers| wait.external(savers, now)) {
            Some(outcome) => QuitDecision::Turn(Turn::Exit(outcome)),
            None if before != self.quit_wait.deadline() => QuitDecision::Turn(Turn::Redraw),
            None => QuitDecision::FallThrough,
        }
    }
    /// Run one step of the session's quit wait over its pending savers: the
    /// survey's answer writes, then the `M-x` history. Echoes the step's
    /// notice; returns the outcome to exit with.
    fn quit_step(
        &mut self,
        step: impl FnOnce(&mut QuitWait, &mut [&mut dyn PendingSave]) -> quit_wait::Step,
    ) -> Option<crate::pick::Outcome> {
        let survey = &mut self.navigation.survey;
        let history = &mut self.frame.command_history;
        let quit_wait::Step { exit, notice } = match self.pick_exit.as_mut() {
            Some(hook) => step(&mut self.quit_wait, &mut [survey, history, hook]),
            None => step(&mut self.quit_wait, &mut [survey, history]),
        };
        if let Some(notice) = notice {
            self.navigation.echo(notice);
            self.frame.display.redraw.request();
            self.frame.echo.clear_notice();
        }
        let outcome = exit?;
        let outcome = match self.pick_exit.as_mut() {
            Some(hook) => hook.outcome(outcome),
            None => outcome,
        };
        if let Err(error) = self.write_result() {
            self.navigation.echo(error);
            self.frame.display.redraw.request();
            self.frame.echo.clear_notice();
            return None;
        }
        Some(outcome)
    }
    /// Write the session's result for the exit the quit wait just granted,
    /// before the terminal is restored. An error keeps the session open, so
    /// no selection is lost to a failed write; a cancel exits regardless,
    /// since its caller uses nothing.
    fn write_result(&self) -> Result<(), String> {
        let Some(file) = &self.result_file else {
            return Ok(());
        };
        let intent = self.quit_wait.exit_intent().unwrap_or_default();
        let result = super::session_result::gather(
            &self.navigation,
            &self.navigation_defaults.directory,
            intent,
        )?;
        match file.write(&result) {
            Err(_) if intent == ExitIntent::Cancel => Ok(()),
            written => {
                written.map_err(|error| format!("Could not write the session result: {error}"))
            }
        }
    }
    /// Collect survey write and replay progress at the early owner phase,
    /// then ask again for a written answer's cancelled reload. Inlined like
    /// the readiness observations: it runs on every turn, at its old loop
    /// site.
    #[inline(always)]
    pub(super) fn poll_survey(&mut self, pending_visit: &mut Option<PendingVisit>) {
        let size = self.frame.display.requested;
        if survey::pending(&self.navigation) {
            if let Some(detail) = survey::take_diagnostic(&mut self.navigation) {
                self.messages.push_error(detail);
            }
            let (mut redraw, replay) = survey::poll(
                &mut self.navigation,
                &self.frame.input.overlay,
                size,
                pending_visit,
            );
            if let Some(command) = replay {
                survey::replaying(&mut self.navigation, true);
                let _ = commands::registered(self, command);
                survey::replaying(&mut self.navigation, false);
                redraw = true;
            }
            let redraw = survey::settle(&mut self.navigation, redraw);
            if let Some(detail) = survey::take_diagnostic(&mut self.navigation) {
                self.messages.push_error(detail);
            }
            if redraw {
                self.frame.display.redraw.request();
                self.frame.echo.clear_notice();
            }
        }
        if pending_visit.is_none() && survey::reload_again(&mut self.navigation) {
            survey::reload(&mut self.navigation, size, pending_visit);
        }
        survey::refresh_lighter(&mut self.navigation);
    }
    /// Check a waiting quit after the savers collected their results this
    /// turn (the `M-x` history and the survey, just before): the outcome to
    /// exit with once no save is pending. One check when no quit waits.
    #[inline(always)]
    pub(super) fn poll_quit_wait(&mut self, now: Instant) -> Option<crate::pick::Outcome> {
        self.quit_wait.deadline()?;
        if let Some(error) = self
            .pick_exit
            .as_mut()
            .and_then(super::pick_invocation::ExitHook::poll)
        {
            self.messages.push_error(error.clone());
            self.navigation.echo(error);
            self.frame.display.redraw.request();
            self.frame.echo.clear_notice();
        }
        self.quit_step(|wait, savers| wait.poll(savers, now))
    }

    /// The launcher's accepted target is still opening, so input waits.
    pub(super) fn launcher_opening(&self) -> bool {
        self.frame.input.overlay.is_none()
            && self
                .navigation
                .app
                .entries
                .as_ref()
                .is_some_and(|entries| entries.launcher_invocation() && entries.opening_pending())
    }

    /// A startup load or a waiting owner (stage, window, pending cursor or an
    /// accepting companion) holds terminal input and its typeahead release.
    pub(super) fn input_waits(&mut self) -> bool {
        self.frame.display.initial_resource.pending()
            || self.navigation.pending_initial_source.is_some()
            || self.navigation.stage_wait.is_some()
            || self.frame.input.window_wait.is_some()
            || self.frame.input.pending_cursor.is_some()
            || self
                .navigation
                .selected_view_mut()
                .companion()
                .is_some_and(|tree| tree.accepting)
    }

    pub(super) fn hold_input(&mut self, input: Event, reason: HoldReason) -> Turn {
        match self.frame.input.hold_or_drop(input, reason) {
            HoldEffect::None => Turn::Continue,
            HoldEffect::Resize(width, height) => {
                self.navigation
                    .app
                    .record_resize(width as usize, height as usize);
                self.frame.display.redraw.request();
                Turn::Continue
            }
            HoldEffect::Quit => {
                super::interaction_context::legacy_handler(
                    "cancel-initial-load",
                    self.navigation.telemetry_path(),
                );
                self.request_user_quit(ExitIntent::Quit, Instant::now())
            }
        }
    }

    // Keep the three per-frame observations at their existing call sites.
    #[inline(always)]
    pub(super) fn observe_readiness(
        &mut self,
        now: Instant,
        external_pending: bool,
        diagnostic_pending: bool,
    ) {
        let (task_ready, render_ready) =
            super::interaction_readiness::phases(self, external_pending);
        self.frame.input.interaction_timing.ready(
            now,
            task_ready,
            render_ready,
            diagnostic_pending,
        );
    }

    /// Admit and retain the pre-mutation owner in one boundary. Pointer adapters
    /// use this before changing focus or accepting an outline destination.
    pub(super) fn admit_command(&mut self, command: ViewCommand) -> bool {
        #[cfg(feature = "ext")]
        commands::guest::admitted(self, command);
        self.frame
            .input
            .admit_command(command, Some(self.navigation.telemetry_path()), None)
    }

    pub(super) fn admit_owned_command(&mut self, command: ViewCommand) -> bool {
        #[cfg(feature = "ext")]
        commands::guest::admitted(self, command);
        self.frame.input.admit_command(
            command,
            Some(self.navigation.telemetry_path()),
            Some(self.navigation.major_mode()),
        )
    }

    /// Hold the complete frame while any visible buffer prepares styled rows.
    pub(super) fn hold_visible_window_frame(&mut self, now: Instant) -> bool {
        let display = &mut self.frame.display;
        hold_visible_styling(
            &mut self.navigation,
            &display.leaves,
            window::WindowRef {
                frame: self.frame.selection.id(),
                window: self.frame.selection.selected(),
            },
            &self.frame.input.overlay,
            &mut display.styling_hold_since,
            now,
        )
    }
}

impl SessionRuntime {
    /// The session's buffer list as the selected window sees it, over every
    /// live window of the frame in tree order, shown or not.
    #[cfg(test)]
    pub(super) fn buffer_list(&self) -> navigation::buffer_list::SessionBuffers {
        self.navigation.buffer_list(self.frame.window_order())
    }

    /// A replacement entry opening revokes both its window's pending acceptance
    /// and the frame command that could commit that old selection.
    pub(super) fn cancel_entry_acceptance(&mut self) {
        self.frame.input.cancel_deferred(ViewCommand::MenuAccept);
        self.frame.input.cancel_deferred(ViewCommand::PickerAccept);
        if let Some(entries) = self.navigation.app.entries.as_mut() {
            entries.cancel_accept();
        }
    }

    pub(super) fn replay_window_change(&mut self, change: WindowChange) {
        if change == WindowChange::Refit {
            self.frame.input.deferred_event =
                Some(InputEvent::synthetic(self.frame.display.refit_event()));
        }
    }

    pub(super) fn finish_open_effects(&mut self) {
        if let Some(job) = &self.navigation.pending_source_open {
            job.record_opening(&mut self.messages);
        }
        self.frame.echo.clear_notice();
    }

    /// `q` on a window's last buffer in a split: delete the window and kill
    /// its buffer unless another window shows it.
    pub(super) fn quit_window(&mut self) -> WindowChange {
        let deleted = self.delete_selected_window(true);
        self.frame.display.redraw.request();
        if deleted && self.selected_needs_fit() {
            WindowChange::Refit
        } else {
            WindowChange::None
        }
    }

    /// Activate the maps of the focused window's major and minor modes, or
    /// of the open overlay, before the keymap reads input.
    pub(super) fn activate_key_modes(&mut self) {
        let minors = active_minor_modes(
            &MinorModeFacts::of(
                &self.navigation,
                &self.frame.input.overlay,
                &self.frame.input.keymap,
            ),
            ActiveFor::Keys,
        );
        self.frame
            .input
            .keymap
            .set_modes(self.navigation.major_mode(), &minors);
    }

    pub(super) fn count_pointer_click(&mut self, mouse: MouseEvent, target: window::MouseTarget) {
        if mouse.kind != MouseEventKind::Down(MouseButton::Left) {
            return;
        }
        let count = self.frame.input.clicks.press(
            (mouse.column as usize, mouse.row as usize),
            Instant::now(),
            ClickOwner {
                target,
                runtime: self
                    .navigation
                    .displayed_identity
                    .as_ref()
                    .and_then(|id| id.runtime()),
            },
        );
        let view = self.navigation.selected_view_mut();
        if let Some(tree) = view.companion_mut() {
            tree.repeated_click = count > 1;
        }
        if let Some(entries) = view.entry_window() {
            entries.repeat_pointer_click(count > 1);
        }
    }

    /// Cancel only a region capture; an unapplied divider move keeps its owner.
    #[inline]
    pub(super) fn cancel_region_drag(&mut self) {
        if matches!(self.frame.input.drag, Some(FrameDrag::Region(_))) {
            self.frame.input.drag = None;
            self.clear_region_wait();
        }
    }
    fn clear_region_wait(&mut self) {
        if matches!(
            self.frame.input.input_deadline,
            Some(InputDeadline::EdgeScroll(_))
        ) {
            self.frame.input.input_deadline = None;
        }
        if matches!(self.frame.input.window_wait, Some(WindowWait::BodyFrame)) {
            self.frame.input.window_wait = None;
        }
    }
    /// Named body commands enter only with a currently painted point proof.
    pub(super) fn mouse_point_command(&mut self, command: ViewCommand) {
        if let Some(mouse) = self.frame.input.body_event.take() {
            if let Some(FrameDrag::Region(drag)) = self.frame.input.drag.as_mut() {
                match command {
                    ViewCommand::MouseSetPoint => {
                        if mouse.kind != MouseEventKind::Up(MouseButton::Left) {
                            drag.selecting = false;
                        }
                    }
                    ViewCommand::MouseDragRegion | ViewCommand::MouseExtendRegion => {
                        drag.selecting = true;
                    }
                    _ => return,
                }
            }
            self.region_drag_input(mouse);
            return;
        }
        let Some((mouse, point)) = self.frame.input.body_pointer.take() else {
            return;
        };
        if mouse.kind != MouseEventKind::Down(MouseButton::Left) {
            return;
        }
        if self
            .navigation
            .position_witness(self.frame.display.presented)
            .as_ref()
            != Some(&point.witness)
            || !self.frame.display.canvas.positions.current(&point.witness)
        {
            return;
        }
        let moved = cursor_dispatch::point_changes_cell(
            self.navigation.selected_view(),
            &self.frame.display.canvas.positions,
            &point,
        );
        let runtime = self
            .navigation
            .displayed_identity
            .as_ref()
            .and_then(|id| id.runtime());
        self.clear_region_wait();
        if matches!(
            self.frame.input.input_deadline,
            Some(InputDeadline::Prefix(_))
        ) {
            self.frame.input.input_deadline = None;
        }
        let view = self.navigation.selected_view_mut();
        if !view.cell_point_valid(&point) {
            return;
        }
        let link = self.frame.input.body_link.take();
        let preserve_point = link.is_some();
        mark_state::mouse_point(
            view,
            (!preserve_point).then(|| point.clone()),
            moved,
            command == ViewCommand::MouseExtendRegion && !preserve_point,
        );
        if matches!(
            command,
            ViewCommand::MouseDragRegion | ViewCommand::MouseExtendRegion
        ) {
            self.frame.input.drag = Some(FrameDrag::Region(RegionDrag {
                origin: point,
                runtime,
                link,
                anchor: (!preserve_point).then(|| view.command_mark()).flatten(),
                pressed: (
                    mouse
                        .column
                        .saturating_add(self.frame.display.presented.rects.total.x as u16),
                    mouse
                        .row
                        .saturating_add(self.frame.display.presented.rects.total.y as u16),
                ),
                latest: None,
                pointer: (0, 0),
                reveal_pending: false,
                release_context: None,
                moved: false,
                released: false,
                selecting: true,
            }));
        }
        self.frame.display.redraw.request();
    }

    // Called only after the body binding has run through commands::execute.
    fn region_drag_input(&mut self, mouse: MouseEvent) -> bool {
        let Some(FrameDrag::Region(drag)) = self.frame.input.drag.as_mut() else {
            return false;
        };
        let at = (mouse.column, mouse.row);
        drag.moved |= at != drag.pressed;
        drag.latest = Some(at);
        drag.pointer = at;
        drag.released = mouse.kind == MouseEventKind::Up(MouseButton::Left);
        if drag.released {
            drag.release_context = event_trace::current();
        }
        let released = drag.released;
        let clear = drag.released
            || !drag.selecting
            || !drag.moved
            || drag
                .edge_direction(drag.origin.witness.body, self.frame.display.surface.height)
                .is_none();
        let arm = !drag.reveal_pending;
        if clear {
            self.clear_region_wait();
        } else if arm {
            self.frame
                .input
                .input_deadline
                .get_or_insert(InputDeadline::EdgeScroll(
                    Instant::now() + REGION_SCROLL_INTERVAL,
                ));
        }
        if released {
            self.frame.input.window_wait = Some(WindowWait::BodyFrame);
        }
        self.frame.display.redraw.request();
        true
    }

    fn apply_region_drag(&mut self) {
        let Some(FrameDrag::Region(mut drag)) = self.frame.input.drag.take() else {
            return;
        };
        let Some(current) = drag.witness(&self.navigation, self.frame.display.presented) else {
            self.clear_region_wait();
            return;
        };
        let pointer = drag
            .latest
            .take()
            .or_else(|| drag.reveal_pending.then_some(drag.pointer));
        if let Some((column, row)) = pointer.filter(|_| drag.moved || !drag.selecting) {
            let body = current.body;
            if body.width == 0 || body.height == 0 {
                self.clear_region_wait();
                return;
            }
            let column = (column as usize).clamp(body.x, body.x.saturating_add(body.width) - 1);
            let row = (row as usize).clamp(body.y, body.y.saturating_add(body.height) - 1);
            let origin = self.frame.display.presented.rects.total;
            if let Some(point) = row
                .checked_sub(origin.y)
                .zip(column.checked_sub(origin.x))
                .and_then(|(row, column)| cursor_dispatch::pointer_point(self, row, column))
                .or_else(|| {
                    let backward = drag.edge_direction(body, self.frame.display.surface.height)?;
                    // Empty projected rows have no pointer authority. Reuse the
                    // accepted image's nearest proved row, then its pointer proof.
                    let edge = self
                        .frame
                        .display
                        .canvas
                        .positions
                        .nearest_row_cell(&current, row, backward)?;
                    cursor_dispatch::pointer_point(
                        self,
                        edge.row.checked_sub(origin.y)?,
                        column.checked_sub(origin.x)?,
                    )
                })
            {
                let view = self.navigation.selected_view_mut();
                if view.cell_point_valid(&point)
                    && let Some(marks) = view.region_marks().cloned()
                {
                    if !drag.selecting {
                        mark_state::mouse_point(view, None, true, false);
                        drag.link = None;
                    } else {
                        if drag.anchor.is_none() && drag.link.is_some() {
                            mark_state::mouse_point(view, Some(drag.origin.clone()), true, false);
                            drag.anchor = view.command_mark();
                            drag.link = None;
                        }
                        if !marks.active()
                            && let Some(anchor) = drag.anchor.take()
                        {
                            mark_state::start_temporary(view, anchor);
                        }
                    }
                    cursor_dispatch::install_stop(view, point, true);
                    drag.reveal_pending = false;
                    if matches!(self.frame.input.window_wait, Some(WindowWait::BodyFrame)) {
                        self.frame.input.window_wait = None;
                    }
                    if !drag.released
                        && drag.selecting
                        && drag
                            .edge_direction(body, self.frame.display.surface.height)
                            .is_some()
                    {
                        self.frame
                            .input
                            .input_deadline
                            .get_or_insert(InputDeadline::EdgeScroll(
                                Instant::now() + REGION_SCROLL_INTERVAL,
                            ));
                    } else {
                        self.clear_region_wait();
                    }
                } else {
                    self.clear_region_wait();
                    return;
                }
            } else if self.frame.display.canvas.positions.current(&current) {
                drag.reveal_pending = false;
                self.clear_region_wait();
            }
        }
        if drag.released
            && !drag.moved
            && current == drag.origin.witness
            && self
                .frame
                .display
                .canvas
                .positions
                .current(&drag.origin.witness)
        {
            self.frame.input.released_link =
                drag.link.take().map(|link| (link, drag.release_context));
        }
        if drag.released && !drag.reveal_pending {
            self.clear_region_wait();
        }
        if !drag.released || drag.reveal_pending {
            self.frame.input.drag = Some(FrameDrag::Region(drag));
        }
    }

    /// Only an armed deadline may reveal a row. Point waits for successful paint.
    pub(super) fn scroll_region_drag(&mut self, now: Instant) -> bool {
        if !matches!(self.frame.input.input_deadline, Some(InputDeadline::EdgeScroll(due)) if now >= due)
        {
            return false;
        }
        let Some(FrameDrag::Region(mut drag)) = self.frame.input.drag.take() else {
            return false;
        };
        self.frame.input.input_deadline = None;
        if drag.latest.is_some() {
            self.frame.input.drag = Some(FrameDrag::Region(drag));
            return false;
        }
        let Some(witness) = drag
            .witness(&self.navigation, self.frame.display.presented)
            .filter(|_| self.frame.input.overlay.is_none())
        else {
            return false;
        };
        let revealed = drag
            .edge_direction(witness.body, self.frame.display.surface.height)
            .is_some_and(|forward| {
                motion::reveal_cell_edge(self.navigation.selected_view_mut(), forward, 1)
            });
        if revealed {
            drag.reveal_pending = true;
            self.frame.input.window_wait = Some(WindowWait::BodyFrame);
            self.frame.input.replay_after_present = Some(ReplayAfterPresent::Drag);
            self.frame.display.redraw.request();
        }
        self.frame.input.drag = Some(FrameDrag::Region(drag));
        revealed
    }

    /// Mouse input on the divider between two windows, or any mouse input
    /// while a divider is dragged. A press on the divider runs the command
    /// the keymap binds there (`<vertical-line> <down-mouse-1>` runs
    /// `core/mouse-drag-vertical-line`), and goes on as usual when nothing
    /// is bound; drag motion records the pointer's
    /// axis coordinate for the next frame; the release moves the boundary there and
    /// ends the drag. True when the input was used here.
    pub(super) fn divider_input(&mut self, mouse: MouseEvent) -> bool {
        let column = mouse.column as usize;
        // The confirmation window and the file information panel cover the
        // frame: the divider is not there, and they take the input.
        if matches!(
            self.frame.input.overlay,
            Overlay::Confirm(_) | Overlay::FileInfo(_)
        ) {
            self.frame.input.drag = None;
            if self.frame.input.divider_hover.take().is_some() {
                self.frame.display.redraw.request();
            }
            return false;
        }
        // A picker or prompt opened during a drag ends it: it keeps the
        // window layout it opened with.
        if !self.frame.input.overlay.is_none() {
            self.frame.input.drag = None;
        }
        if let Some(line) = self
            .frame
            .input
            .drag
            .as_ref()
            .and_then(FrameDrag::divider)
            .map(|drag| drag.line)
        {
            super::pointer_context::route(
                self.frame.display.presented,
                self.frame.display.presenter.presented_serial(),
                line,
                mouse,
            );
        }
        if let Some(drag) = self
            .frame
            .input
            .drag
            .as_mut()
            .and_then(FrameDrag::divider_mut)
        {
            match mouse.kind {
                MouseEventKind::Drag(MouseButton::Left) => {
                    drag.position = Some(match drag.line {
                        window::MouseTarget::HorizontalLine(_) => mouse.row as usize,
                        _ => column,
                    });
                    self.frame.display.redraw.request();
                    return true;
                }
                MouseEventKind::Up(MouseButton::Left) => {
                    drag.position = Some(match drag.line {
                        window::MouseTarget::HorizontalLine(_) => mouse.row as usize,
                        _ => column,
                    });
                    self.apply_drag();
                    self.frame.input.drag = None;
                    self.frame.input.divider_hover = None;
                    self.frame.display.redraw.request();
                    return true;
                }
                MouseEventKind::ScrollUp
                | MouseEventKind::ScrollDown
                | MouseEventKind::ScrollLeft
                | MouseEventKind::ScrollRight => return true,
                // The release went elsewhere (outside the terminal): the
                // drag ends where it was, and this input acts as usual.
                _ => {
                    self.apply_drag();
                    self.frame.input.drag = None;
                    self.frame.display.redraw.request();
                }
            }
        }
        let Some(line) = self.divider_at(column, mouse.row as usize) else {
            if self.frame.input.divider_hover.take().is_some() {
                self.frame.display.redraw.request();
            }
            return false;
        };
        // Filename chrome keeps its existing, more specific pointer binding.
        // The remaining modeline cells expose the resize boundary.
        if matches!(
            mouse.kind,
            MouseEventKind::Down(MouseButton::Left) | MouseEventKind::Moved
        ) && let window::MouseTarget::HorizontalLine(owner) = line
        {
            let placed = std::iter::once(&self.frame.display.presented)
                .chain(self.frame.display.others.iter())
                .find(|layout| layout.window == owner);
            let view = if owner == self.frame.selection.selected() {
                Some(self.navigation.window())
            } else {
                self.navigation
                    .parked_view(self.reference(owner))
                    .map(|view| view.view())
            };
            if let (Some(layout), Some(view)) = (placed, view)
                && modeline_filename_hit(
                    view,
                    layout.rects.modeline.width,
                    mouse.row as usize,
                    column.saturating_sub(layout.rects.modeline.x),
                    layout.rects.modeline.y,
                )
            {
                return false;
            }
        }
        super::pointer_context::route(
            self.frame.display.presented,
            self.frame.display.presenter.presented_serial(),
            line,
            mouse,
        );
        match mouse.kind {
            MouseEventKind::Down(_) => {
                // The pointer is on the divider, over no link.
                self.pointer_off_links();
                // A picker or prompt keeps its window layout.
                if !self.frame.input.overlay.is_none() {
                    return true;
                }
                self.activate_key_modes();
                match self.frame.input.keymap.mouse_command(
                    if matches!(line, window::MouseTarget::HorizontalLine(_)) {
                        keymap::PointerArea::ModeLine
                    } else {
                        keymap::PointerArea::VerticalLine
                    },
                    mouse,
                ) {
                    Some(ViewCommand::MouseDragVerticalLine | ViewCommand::MouseDragModeLine) => {
                        self.frame.input.drag = Some(FrameDrag::Divider(DividerDrag {
                            line,
                            position: None,
                        }));
                        true
                    }
                    // Another command bound there runs as a key bound to
                    // it would.
                    Some(command) => {
                        self.frame.input.deferred_command = Some(command);
                        self.frame.input.deferred_event = Some(InputEvent::synthetic(Event::Key(
                            KeyEvent::new(KeyCode::Null, KeyModifiers::NONE),
                        )));
                        true
                    }
                    None => false,
                }
            }
            MouseEventKind::Moved => {
                self.pointer_off_links();
                if self.frame.input.divider_hover.replace(line) != Some(line) {
                    self.frame.display.redraw.request();
                }
                true
            }
            MouseEventKind::Up(_) | MouseEventKind::Drag(_) => true,
            _ => false,
        }
    }

    /// Move the dragged boundary to the pointer's latest coordinate and lay the
    /// windows out for it, as a resize of the frame does: the drawing path
    /// calls this once per frame. True when the windows changed.
    pub(super) fn apply_drag(&mut self) -> bool {
        if self.frame.input.drag.is_none() {
            return false;
        }
        if !self.frame.input.overlay.is_none() {
            self.cancel_region_drag();
            self.frame.input.drag = None;
        }
        if matches!(self.frame.input.drag, Some(FrameDrag::Region(_))) {
            self.apply_region_drag();
            return false;
        }
        let Some(drag) = self
            .frame
            .input
            .drag
            .as_mut()
            .and_then(FrameDrag::divider_mut)
        else {
            return false;
        };
        let (line, Some(position)) = (drag.line, drag.position.take()) else {
            return false;
        };
        let surface = self.frame.display.surface;
        let root = self.window_root();
        let moved = match line {
            window::MouseTarget::VerticalLine(window)
            | window::MouseTarget::HorizontalLine(window) => {
                let axis = if matches!(line, window::MouseTarget::HorizontalLine(_)) {
                    window::Axis::Rows
                } else {
                    window::Axis::Columns
                };
                // Row boundaries occupy the upper window's last modeline row.
                let edge = position.saturating_add(usize::from(axis == window::Axis::Rows));
                self.frame.selection.drag_line(root, window, axis, edge)
            }
            window::MouseTarget::CompanionLine(window) => {
                let Some(&(_, rect)) = self
                    .frame
                    .display
                    .leaves
                    .iter()
                    .find(|(id, _)| *id == window)
                else {
                    return false;
                };
                let columns = window::ResponsivePolicy::tree_columns(
                    rect.width,
                    position.saturating_sub(rect.x),
                );
                window::TreeShare::new(columns, rect.width)
                    .is_some_and(|share| self.frame.selection.set_tree_share(window, share))
            }
            _ => false,
        };
        if !moved {
            return false;
        }
        self.frame.display.ghost = true;
        self.lay_out_windows(surface);
        self.frame.display.canvas.positions.failed();
        self.frame.display.redraw.request();
        true
    }

    /// The divider under (`column`, `row`) as the frame last laid it out:
    /// the one between two windows, or one beside a window's tree.
    fn divider_at(&self, column: usize, row: usize) -> Option<window::MouseTarget> {
        let display = &self.frame.display;
        let presented = display.presented;
        window::vertical_line_at(
            &display.dividers,
            &display.leaves,
            0..display.surface.height,
            column,
            row,
        )
        .filter(|target| {
            let window::MouseTarget::VerticalLine(owner) = target else {
                return false;
            };
            std::iter::once(&presented)
                .chain(display.others.iter())
                .find(|layout| layout.window == *owner)
                .is_some_and(|layout| row <= layout.rects.modeline.y)
        })
        .or_else(|| window::horizontal_line_at(&display.leaves, column, row))
        .or_else(|| {
            std::iter::once(&presented)
                .chain(display.others.iter())
                .find(|layout| {
                    layout.divider.is_some_and(|divider| {
                        (divider.x..divider.x + divider.width).contains(&column)
                            && (divider.y..divider.y + divider.height).contains(&row)
                    })
                })
                .map(|layout| window::MouseTarget::CompanionLine(layout.window))
        })
    }

    /// Whether `mouse` presses another visible window.
    pub(super) fn presses_other_window(&self, mouse: MouseEvent) -> bool {
        matches!(mouse.kind, MouseEventKind::Down(_))
            && self
                .frame
                .display
                .others
                .iter()
                .any(|other| other.window_contains(mouse.column as usize, mouse.row as usize))
    }

    /// Release a held window change once nothing is opening.
    pub(super) fn release_window_wait(&mut self) {
        match self.frame.input.window_wait.take() {
            Some(WindowWait::Command(command, key)) => {
                self.frame.input.deferred_command = Some(command);
                self.frame.input.deferred_event =
                    key.map(|key| InputEvent::synthetic(Event::Key(key)));
            }
            Some(WindowWait::Press(press)) => {
                self.frame.input.deferred_event = Some(InputEvent::synthetic(press))
            }
            Some(WindowWait::Link(press)) if self.parked_link_current(&press) => {
                self.select_other_link_press(press);
            }
            Some(WindowWait::BodyFrame) => {
                self.frame.input.window_wait = Some(WindowWait::BodyFrame)
            }
            Some(WindowWait::Link(_)) | None => {}
        }
    }

    /// Capture the actual parked link before a focus change or opening wait.
    pub(super) fn accepted_other_link(&self, mouse: MouseEvent) -> Option<AcceptedLinkPress> {
        if !self.frame.input.overlay.is_none()
            || self.other_link_command(mouse) != Some(ViewCommand::OpenLinkOtherWindow)
        {
            return None;
        }
        let other = self
            .frame
            .display
            .others
            .iter()
            .copied()
            .find(|layout| layout.window_contains(mouse.column as usize, mouse.row as usize))?;
        let routed = other.route_mouse(mouse)?;
        if !matches!(routed.target, window::MouseTarget::Window(_)) {
            return None;
        }
        let origin = self.reference(other.window);
        let runtime = self.navigation.parked_runtime(origin)?;
        let view = self.navigation.parked_view(origin)?;
        let witness = view.position_witness(runtime.buffer, other);
        if !self
            .frame
            .display
            .accepted_parked
            .iter()
            .any(|(owner, accepted)| *owner == runtime && accepted == &witness)
        {
            return None;
        }
        let link = view.presented_link(routed.event, other, routed.target)?;
        super::pointer_context::target(std::path::Path::new(&link.target));
        super::pointer_context::capture(
            other,
            self.frame.display.presenter.presented_serial(),
            if link.anchor {
                crate::event_trace::PointerRegion::Anchor
            } else {
                crate::event_trace::PointerRegion::Link
            },
            link.prepared_offset,
            None,
        );
        if let Some(key) = self.navigation.store.resource_snapshot(runtime.buffer) {
            super::pointer_context::owner(view.major_mode(), &key.0);
        }
        Some(AcceptedLinkPress {
            mouse,
            origin,
            runtime,
            witness,
            link,
        })
    }

    pub(super) fn other_link_command(&self, mouse: MouseEvent) -> Option<ViewCommand> {
        if mouse.kind != MouseEventKind::Down(MouseButton::Left) {
            return None;
        }
        let layout = self
            .frame
            .display
            .others
            .iter()
            .copied()
            .find(|layout| layout.window_contains(mouse.column as usize, mouse.row as usize))?;
        let routed = layout.route_mouse(mouse)?;
        if !matches!(routed.target, window::MouseTarget::Window(_)) {
            return None;
        }
        let view = self.navigation.parked_view(self.reference(layout.window))?;
        self.frame.input.keymap.mouse_command_for(
            view.major_mode(),
            &[],
            keymap::PointerArea::DocumentLink,
            routed.event,
        )
    }

    fn parked_link_current(&self, press: &AcceptedLinkPress) -> bool {
        if !self.frame.input.overlay.is_none() {
            return false;
        }
        let Some(layout) = self
            .frame
            .display
            .others
            .iter()
            .copied()
            .find(|layout| self.reference(layout.window) == press.origin)
        else {
            return false;
        };
        let Some(runtime) = self.navigation.parked_runtime(press.origin) else {
            return false;
        };
        let Some(view) = self.navigation.parked_view(press.origin) else {
            return false;
        };
        runtime == press.runtime
            && view.position_witness(runtime.buffer, layout) == press.witness
            && self
                .frame
                .display
                .accepted_parked
                .iter()
                .any(|(owner, witness)| *owner == runtime && witness == &press.witness)
    }

    fn select_other_link_press(&mut self, press: AcceptedLinkPress) -> OtherWindowInput {
        if self.navigation.staging() {
            self.frame.input.window_wait = Some(WindowWait::Link(press));
            return OtherWindowInput::Consumed;
        }
        if !self.select_window(press.origin.window) {
            return OtherWindowInput::Consumed;
        }
        self.frame.hide_other_windows();
        self.frame.input.replay_link_mouse = Some(press.mouse);
        self.frame.input.replay_after_present = Some(ReplayAfterPresent::Link(press));
        OtherWindowInput::Selected
    }

    /// The freshly presented selected view must still be the link's original
    /// interpretation and projection; its new link hit is never consulted.
    #[cfg(test)]
    pub(super) fn take_presented_link(
        &mut self,
        layout: window::FrameLayout,
    ) -> Option<buffer::SelectedLink> {
        self.frame.take_presented_link(&self.navigation, layout)
    }

    /// Companion input uses the same named preview commands and completed-frame
    /// witness as entry previews. A wheel leaves the host unselected; a proved
    /// body press selects it and opens the clicked source cell.
    pub(super) fn auxiliary_input(&mut self, mouse: MouseEvent) -> io::Result<bool> {
        if !self.frame.input.overlay.is_none() {
            return Ok(false);
        }
        if self.frame.input.keymap.mouse_command_for(
            self.navigation.major_mode(),
            &[keymap::Mode::Minibuffer],
            keymap::PointerArea::PreviewContent,
            mouse,
        ) == Some(ViewCommand::PreviewHover)
        {
            let serial = self.frame.display.presenter.presented_serial();
            self.frame.display.redraw |=
                self.navigation.window_mut().auxiliary_hover(mouse, serial);
            let mut hovered = self
                .navigation
                .window()
                .auxiliary_hover_title()
                .map(|_| self.navigation.selected_window_ref().window);
            let frame = self.frame.selection.id();
            for layout in &self.frame.display.others {
                if let Some(view) = self.navigation.parked_view_mut(window::WindowRef {
                    frame,
                    window: layout.window,
                }) {
                    self.frame.display.redraw |= view.view_mut().auxiliary_hover(mouse, serial);
                    if view.view().auxiliary_hover_title().is_some() {
                        hovered = Some(layout.window);
                    }
                }
            }
            if let Some(window) = hovered {
                self.frame.input.hover_window = Some(window);
            }
        }
        let contains = |layout: window::FrameLayout| {
            layout.link_preview.is_some_and(|rect| {
                (mouse.column as usize)
                    .checked_sub(rect.x)
                    .is_some_and(|column| column < rect.width)
                    && (mouse.row as usize)
                        .checked_sub(rect.y)
                        .is_some_and(|row| row < rect.height)
            })
        };
        let layout = if contains(self.frame.display.presented) {
            Some(self.frame.display.presented)
        } else {
            self.frame
                .display
                .others
                .iter()
                .copied()
                .find(|layout| contains(*layout))
        };
        let Some(layout) = layout else {
            return Ok(false);
        };
        let reference = self.reference(layout.window);
        let selected = layout.window == self.frame.selection.selected();
        let owner = if selected {
            self.navigation
                .displayed_identity
                .as_ref()
                .and_then(|identity| identity.runtime())
        } else {
            self.navigation.parked_runtime(reference)
        };
        let Some(owner) = owner else {
            return Ok(false);
        };
        let mode = if selected {
            self.navigation.major_mode()
        } else {
            let Some(view) = self.navigation.parked_view(reference) else {
                return Ok(false);
            };
            view.major_mode()
        };
        let command = self.frame.input.keymap.mouse_command_for(
            mode,
            &[keymap::Mode::Minibuffer],
            keymap::PointerArea::PreviewContent,
            mouse,
        );
        let Some(
            command @ (ViewCommand::PreviewScrollUp
            | ViewCommand::PreviewScrollDown
            | ViewCommand::PreviewOpenPoint
            | ViewCommand::PreviewHover),
        ) = command
        else {
            return Ok(false);
        };
        // This accepted companion allocation identifies a region, not a
        // source point. The provider still validates its own content witness.
        super::pointer_context::capture(
            layout,
            self.frame.display.presenter.presented_serial(),
            crate::event_trace::PointerRegion::Preview,
            None,
            None,
        );
        if command == ViewCommand::PreviewHover {
            let path = if selected {
                Some(self.navigation.telemetry_path())
            } else {
                self.navigation
                    .store
                    .resource_snapshot(owner.buffer)
                    .map(|key| key.0.as_path())
            };
            self.frame.input.admit_command(command, path, Some(mode));
            return Ok(true);
        }
        if command == ViewCommand::PreviewOpenPoint {
            let (row, column) = (mouse.row as usize, mouse.column as usize);
            if !link_preview::Companion::contains_body(layout, row, column) {
                return Ok(true);
            }
            let serial = self.frame.display.presenter.presented_serial();
            if !selected {
                if !self.navigation.parked_link_preview_point(
                    reference,
                    owner.buffer,
                    command,
                    row,
                    column,
                    serial,
                )? {
                    return Ok(true);
                }
                self.select_other_press(layout.window, mouse);
            } else {
                let size = (
                    self.frame.display.requested.width,
                    self.frame.display.requested.height,
                );
                if self
                    .frame
                    .input
                    .keymap
                    .mouse_command(keymap::PointerArea::PreparedAction, mouse)
                    == Some(ViewCommand::InspectAction)
                    && self.navigation.inspect_link_preview_action(
                        owner.buffer,
                        row,
                        column,
                        serial,
                    )?
                {
                    self.admit_command(ViewCommand::InspectAction);
                    self.frame.display.redraw.request();
                    return Ok(true);
                }
                self.navigation.open_link_preview_point(
                    owner.buffer,
                    command,
                    row,
                    column,
                    serial,
                    size,
                )?;
            }
            self.frame.display.redraw.request();
            return Ok(true);
        }
        let serial = self.frame.display.presenter.presented_serial();
        if selected {
            self.navigation.window_mut().auxiliary_scroll(
                owner.buffer,
                command,
                mouse.row as usize,
                mouse.column as usize,
                serial,
            )?;
        } else if let Some(view) = self.navigation.parked_view_mut(reference) {
            view.view_mut().auxiliary_scroll(
                owner.buffer,
                command,
                mouse.row as usize,
                mouse.column as usize,
                serial,
            )?;
        }
        self.frame.display.redraw.request();
        Ok(true)
    }

    /// Route `mouse` to the other visible window under it, if any. A press
    /// selects that window, as in Emacs, and continues there; the wheel
    /// scrolls it without selecting it.
    pub(super) fn other_window_input(&mut self, mouse: MouseEvent) -> OtherWindowInput {
        let (column, row) = (mouse.column as usize, mouse.row as usize);
        let Some(other) = self
            .frame
            .display
            .others
            .iter()
            .copied()
            .find(|other| other.window_contains(column, row))
        else {
            return OtherWindowInput::NotOther;
        };
        let Some(routed) = other.route_mouse(mouse) else {
            if mouse.kind == MouseEventKind::Moved {
                self.pointer_off_links();
            }
            return OtherWindowInput::Consumed;
        };
        // The confirmation window and the file information page cover the
        // windows: nothing under them is hovered.
        if matches!(
            self.frame.input.overlay,
            Overlay::Confirm(_) | Overlay::FileInfo(_)
        ) {
            self.pointer_off_links();
            return OtherWindowInput::Consumed;
        }
        super::pointer_context::route(
            other,
            self.frame.display.presenter.presented_serial(),
            routed.target,
            mouse,
        );
        let reference = self.reference(other.window);
        if let Some(runtime) = self.navigation.parked_runtime(reference)
            && let Some(view) = self.navigation.parked_view(reference)
        {
            let witness = view.position_witness(runtime.buffer, other);
            if self
                .frame
                .display
                .accepted_parked
                .iter()
                .any(|(owner, shown)| *owner == runtime && *shown == witness)
                && let Some(key) = self.navigation.store.resource_snapshot(runtime.buffer)
            {
                super::pointer_context::owner(view.major_mode(), &key.0);
            }
        }
        if mouse.kind == MouseEventKind::Moved {
            // The pointer left the selected window: its hover ends there,
            // and the window under the pointer hovers its own links, as
            // Emacs's `mouse-face` does in any window, also while a picker
            // or prompt is open.
            self.pointer_left();
            if self.frame.input.hover_window != Some(other.window) {
                self.clear_other_hover();
            }
            let reference = self.reference(other.window);
            if let Some(view) = self.navigation.parked_view_mut(reference) {
                let view = view.view_mut();
                let in_modeline = (row == other.rects.modeline.y)
                    .then_some(column.saturating_sub(other.rects.modeline.x));
                let command = self.frame.input.keymap.mouse_command_for(
                    view.modeline_mode(),
                    &[],
                    keymap::PointerArea::ModelineFilename,
                    routed.event,
                );
                let path_hover = if let Some(cache) = view.modeline_cache() {
                    self.frame.display.redraw |= cache.hover_at(
                        in_modeline.filter(|_| command == Some(ViewCommand::ModelineHoverPath)),
                    );
                    cache.hovering()
                } else {
                    false
                };
                if let Some(view) = self.navigation.parked_view_mut(reference) {
                    let hover = view.link_hover();
                    self.frame.display.redraw |=
                        hover.hover_link(routed.event, other, routed.target);
                    self.frame.input.hover_window =
                        (path_hover || hover.link_hover_echo().is_some()).then_some(other.window);
                }
            }
            return OtherWindowInput::Consumed;
        }
        // A menu keeps its origin window selected.
        if self.frame.input.overlay.is_menu() {
            return OtherWindowInput::Consumed;
        }
        if let Some(burst) = ScrollBurst::from_event(&Event::Mouse(routed.event)) {
            let reference = self.reference(other.window);
            let preview_command =
                self.navigation
                    .parked_entry_window(reference)
                    .and_then(|(_, mode, entries)| {
                        entries
                            .preview_contains(other, row, column)
                            .then(|| {
                                self.frame.input.keymap.mouse_command_for(
                                    mode,
                                    &[keymap::Mode::Minibuffer],
                                    keymap::PointerArea::PreviewContent,
                                    mouse,
                                )
                            })
                            .flatten()
                    });
            if let Some(command) = preview_command {
                self.frame.optional_dirty |= PREVIEW_READY_DIRTY;
                let serial = self.frame.display.presenter.presented_serial();
                super::pointer_context::capture(
                    other,
                    serial,
                    crate::event_trace::PointerRegion::Preview,
                    None,
                    None,
                );
                let size = (
                    self.frame.display.requested.width,
                    self.frame.display.requested.height,
                );
                let result = self
                    .navigation
                    .with_parked_entry_window(reference, |nav, entries| {
                        entries.preview_pointer(nav, command, row, column, serial, size)
                    });
                if let Some(Err(error)) = result {
                    self.navigation.app.echo_message = Some(error.to_string().into());
                }
                self.frame.display.redraw.request();
                return OtherWindowInput::Consumed;
            }
            if let Some((runtime, mode, entries)) = self.navigation.parked_entry_window(reference) {
                let changed = entry_pointer::dispatch_window(
                    mode,
                    entries,
                    &mut self.frame.input.keymap,
                    other,
                    runtime,
                    self.frame.display.presenter.presented_serial(),
                    mouse,
                );
                self.frame.display.redraw |= changed;
                if changed {
                    self.frame.optional_dirty |= PREVIEW_READY_DIRTY;
                }
                return OtherWindowInput::Consumed;
            }
            let direction = burst.wheel_direction().unwrap_or(0);
            let amount = self.frame.input.wheel_amount(
                Some(routed.target),
                &mut self.navigation.pace,
                direction,
                1,
                Instant::now(),
            );
            let tree = matches!(routed.target, window::MouseTarget::Companion(_));
            // The text moves under the pointer: the hover ends.
            self.clear_other_hover();
            self.scroll_other_window(other.window, Some(tree), amount);
            return OtherWindowInput::Consumed;
        }
        if !matches!(mouse.kind, MouseEventKind::Down(_)) {
            return OtherWindowInput::Consumed;
        }
        if matches!(routed.target, window::MouseTarget::Companion(_))
            && mouse.kind == MouseEventKind::Down(MouseButton::Left)
            && mouse.modifiers.contains(KeyModifiers::CONTROL)
        {
            // Reject an unproved tree visit before selecting its window. A
            // valid press still uses the ordinary focus-and-replay transition.
            if self.frame.display.redraw.pending() {
                return OtherWindowInput::Consumed;
            }
            let reference = self.reference(other.window);
            let Some(view) = self.navigation.parked_view_mut(reference) else {
                return OtherWindowInput::Consumed;
            };
            if self.frame.input.keymap.mouse_command_for(
                view.major_mode(),
                &[keymap::Mode::Tree],
                keymap::PointerArea::OutlineTree,
                routed.event,
            ) != Some(ViewCommand::SelectAndHideTree)
                || window::companion_node_click(
                    view.companion_view(),
                    routed.event,
                    other.body_input(routed.target),
                )
                .is_none()
            {
                return OtherWindowInput::Consumed;
            }
        }
        if self.other_link_command(mouse) == Some(ViewCommand::OpenLinkOtherWindow) {
            return self
                .accepted_other_link(mouse)
                .map_or(OtherWindowInput::Consumed, |press| {
                    self.select_other_link_press(press)
                });
        }
        self.select_other_press(other.window, mouse)
    }

    /// Reuse the normal focus-and-replay transition for a press in another
    /// window, including a press on its companion's proved body.
    fn select_other_press(
        &mut self,
        window: window::WindowId,
        mouse: MouseEvent,
    ) -> OtherWindowInput {
        if self.navigation.staging() {
            // The selected window's stage lands first, as `C-x o` waits; the
            // press then selects the other window and lands there.
            self.frame.input.window_wait = Some(WindowWait::Press(Event::Mouse(mouse)));
            return OtherWindowInput::Consumed;
        }
        if !self.select_window(window) {
            return OtherWindowInput::Consumed;
        }
        self.frame.hide_other_windows();
        self.frame.input.replay_after_present =
            Some(ReplayAfterPresent::Press(Event::Mouse(mouse)));
        OtherWindowInput::Selected
    }

    /// A dormant title controller costs one latch check, with no view borrow,
    /// target reconstruction or worker polling on ordinary motion turns.
    #[inline]
    pub(super) fn poll_hover_title(&mut self) -> bool {
        if !self.frame.hover_title.needs_poll() {
            return false;
        }
        let target = super::hover_title::target(&self.navigation, &self.frame);
        self.frame.hover_title.poll(target)
    }

    /// The pointer left the selected window's contents (a frame row, a
    /// divider or another window): clear its link hover.
    pub(super) fn pointer_left(&mut self) {
        if let Some(cache) = self.navigation.window_mut().modeline_cache() {
            self.frame.display.redraw |= cache.hover_at(None);
        }
        let view = self.navigation.selected_view_mut();
        self.frame.display.redraw |= view.clear_link_hover();
        view.pointer_window(None);
    }

    /// The pointer moved to `mouse`: a link hovered in another window ends
    /// once the pointer is no longer over that window.
    pub(super) fn pointer_at(&mut self, mouse: MouseEvent) {
        self.frame.hover_title.request_reconcile();
        let Some(window) = self.frame.input.hover_window else {
            return;
        };
        let (column, row) = (mouse.column as usize, mouse.row as usize);
        if !self
            .frame
            .display
            .others
            .iter()
            .any(|other| other.window == window && other.window_contains(column, row))
        {
            self.clear_other_hover();
        }
    }

    /// Pointer motion over the selected window's frame while an overlay
    /// takes the input. Under a picker or prompt the link under the pointer
    /// still hovers (or the hover ends off it), as Emacs keeps `mouse-face`
    /// live while the minibuffer is open; the confirmation window and the
    /// file information page cover the windows, so the hover ends.
    pub(super) fn overlay_motion(&mut self, routed: window::RoutedMouse) {
        if routed.event.kind != MouseEventKind::Moved || self.frame.input.overlay.is_none() {
            return;
        }
        let hover = selected_link_hover(&mut self.navigation);
        self.frame.display.redraw |= if self.frame.input.overlay.is_menu() {
            hover.hover_link(routed.event, self.frame.display.presented, routed.target)
        } else {
            hover.clear_link_hover()
        };
    }

    /// The pointer is over no window's contents (a divider): no link in
    /// any window stays hovered.
    fn pointer_off_links(&mut self) {
        self.pointer_left();
        self.clear_other_hover();
    }

    /// End the link hover in the window other than the selected one that
    /// holds it, and its echoed target.
    fn clear_other_hover(&mut self) {
        let Some(window) = self.frame.input.hover_window.take() else {
            return;
        };
        let reference = self.reference(window);
        if let Some(view) = self.navigation.parked_view_mut(reference) {
            let view = view.view_mut();
            if let Some(cache) = view.modeline_cache() {
                self.frame.display.redraw |= cache.hover_at(None);
            }
            self.frame.display.redraw |= view.clear_link_hover();
        }
    }

    /// Scroll a window other than the selected one by `amount` wheel rows,
    /// in its tree when `tree` says the pointer is over it.
    pub(super) fn scroll_other_window(
        &mut self,
        window: window::WindowId,
        tree: Option<bool>,
        amount: isize,
    ) {
        let reference = self.reference(window);
        if let Some(view) = self.navigation.parked_view_mut(reference) {
            wheel_pane(view.companion_view(), tree, amount);
            self.frame.display.redraw.request();
        }
    }

    /// Collect finished background styling for every other visible window.
    pub(super) fn poll_other_windows(&mut self) -> bool {
        self.navigation.bind_window_visits();
        let interval = self.frame.display.frame_rate.interval();
        let selected = self.frame.selection.selected();
        let mut changed = false;
        for index in 0..self.frame.display.leaves.len() {
            let (id, _) = self.frame.display.leaves[index];
            if id == selected {
                continue;
            }
            let reference = self.reference(id);
            if let Ok((peer, selections)) =
                self.navigation.attached_window_with_selections(reference)
            {
                changed |= peer.view.poll_background(interval);
                if let Some(entries) = peer.view.entry_window() {
                    changed |= entries.poll_selection(selections);
                }
            }
        }
        changed
    }

    /// Collect finished reflows of the other visible windows; true when
    /// rows changed.
    pub(super) fn poll_other_window_geometry(&mut self) -> bool {
        let interval = self.frame.display.frame_rate.interval();
        let selected = self.frame.selection.selected();
        let mut changed = false;
        for index in 0..self.frame.display.leaves.len() {
            let (id, _) = self.frame.display.leaves[index];
            if id == selected {
                continue;
            }
            let reference = self.reference(id);
            if let Some(view) = self.navigation.parked_view_mut(reference) {
                if self.frame.optional_dirty & PREVIEW_READY_DIRTY != 0
                    && let Some(entries) = view.entry_window()
                {
                    entries.dirty |= super::entry_view::ENTRY_DELIVERY;
                }
                changed |= view.poll_geometry(interval);
            }
        }
        changed
    }

    /// Whether another visible window still waits for rows laid out for its
    /// allocation: the frame is held meanwhile, as for the selected window.
    pub(super) fn other_window_geometry_pending(&mut self) -> bool {
        let selected = self.frame.selection.selected();
        (0..self.frame.display.leaves.len()).any(|index| {
            let (id, _) = self.frame.display.leaves[index];
            id != selected
                && self
                    .navigation
                    .parked_view_mut(self.reference(id))
                    .is_some_and(|view| view.geometry_pending())
        })
    }

    /// Check every accepted window without refreshing shared state.
    pub(super) fn accepted_windows_ready(&self) -> bool {
        let selected = self.navigation.window();
        let layout = self.frame.display.presented;
        !selected.geometry_pending()
            && selected.shared_fresh()
            && self
                .navigation
                .position_witness(layout)
                .is_some_and(|witness| {
                    self.frame
                        .display
                        .canvas
                        .positions
                        .image_current(&witness, self.frame.display.redraw.generation())
                })
            && self.frame.display.others.iter().all(|layout| {
                let reference = self.reference(layout.window);
                let Some(view) = self.navigation.parked_view(reference) else {
                    return false;
                };
                !view.geometry_pending()
                    && view.view().shared_fresh()
                    && !view.view().interaction_pending()
                    && self.link_witness_current(*layout)
            })
    }

    /// Whether the selected window waits for rows laid out for its size.
    fn selected_geometry_pending(&self) -> bool {
        self.navigation.source_view.as_ref().map_or_else(
            || self.navigation.app.reflow_pending(),
            buffer::StyledRows::geometry_pending,
        )
    }

    /// Whether this frame shows ghosts: a divider drag moved the windows and
    /// one of them still waits for its rows, so it shows its old rows in
    /// their own faces. The ghost ends when the rows land.
    pub(super) fn ghosting(&mut self) -> bool {
        if !self.frame.display.ghost {
            return false;
        }
        let pending = self.selected_geometry_pending() || self.other_window_geometry_pending();
        self.frame.display.ghost = pending;
        pending
    }

    /// Whether another visible window still waits for background styling.
    pub(super) fn other_windows_waiting(&mut self) -> bool {
        let selected = self.frame.selection.selected();
        (0..self.frame.display.leaves.len()).any(|index| {
            let (id, _) = self.frame.display.leaves[index];
            id != selected
                && self
                    .navigation
                    .parked_view_mut(self.reference(id))
                    .is_some_and(|view| view.waiting_background())
        })
    }

    /// The selected window's first column on the surface.
    #[cfg(test)]
    pub(super) fn selected_column(&self) -> usize {
        self.frame.selected_column()
    }

    /// Paint every other visible window into its columns beside the
    /// selected window's `layout`, sharing its frame rows, then the dividers.
    /// Only the selected window owns the cursor and presented positions.
    #[cfg(test)]
    pub(super) fn stage_other_entry_rows(&mut self) {
        self.frame.stage_other_entry_rows(&mut self.navigation)
    }

    #[cfg(test)]
    pub(super) fn commit_other_entry_rows(&mut self) {
        self.frame.commit_other_entry_rows(
            &mut self.navigation,
            self.frame.display.presenter.presented_serial(),
            Some(Instant::now()),
        )
    }

    #[cfg(test)]
    pub(super) fn draw_other_windows(&mut self, layout: window::FrameLayout) -> io::Result<()> {
        self.frame.draw_other_windows(&mut self.navigation, layout)
    }

    fn reference(&self, window: window::WindowId) -> window::WindowRef {
        self.frame.reference(window)
    }

    /// Commit only the parked content geometries that reached the terminal.
    #[cfg(test)]
    pub(super) fn commit_parked_link_witnesses(&mut self) {
        self.frame.commit_parked_link_witnesses(&self.navigation)
    }

    /// A link hit may use current rows only when their projection and
    /// allocation still match a successfully presented window.
    pub(super) fn link_witness_current(&self, layout: window::FrameLayout) -> bool {
        if layout.window == self.frame.selection.selected() {
            return self
                .navigation
                .position_witness(layout)
                .is_some_and(|witness| self.frame.display.canvas.positions.current(&witness));
        }
        let reference = self.reference(layout.window);
        let Some(runtime) = self.navigation.parked_runtime(reference) else {
            return false;
        };
        let Some(view) = self.navigation.parked_view(reference) else {
            return false;
        };
        let witness = view.position_witness(runtime.buffer, layout);
        self.frame
            .display
            .accepted_parked
            .iter()
            .any(|(owner, accepted)| *owner == runtime && accepted == &witness)
    }

    /// Lay the frame's windows out on `surface`, the terminal, and fit every
    /// visible parked window to its columns. Returns the selected window's
    /// allocation, which becomes the size every view sizing reads.
    pub(super) fn lay_out_windows(&mut self, surface: ScreenSize) -> ScreenSize {
        if self.navigation.app.entries.is_some() {
            self.frame.optional_dirty |= PREVIEW_READY_DIRTY;
        }
        let panel = self.navigation.window().frame_layout();
        let display = &mut self.frame.display;
        if display.surface != surface {
            self.frame.optional_dirty |= DISK_CONTEXT_DIRTY;
        }
        display.surface = surface;
        display.frame_rate = display.frame_rate.resized(surface.width);
        let selected = self.frame.selection.selected();
        let (requested, applied) = self.frame.selection.layout_with_panel(
            surface,
            panel,
            display.minibuffer_extra,
            &mut display.leaves,
            &mut display.dividers,
            &mut display.layout_stack,
        );
        for index in 0..self.frame.display.leaves.len() {
            let (id, rect) = self.frame.display.leaves[index];
            if id == selected {
                continue;
            }
            let reference = self.reference(id);
            let share = self.frame.selection.tree_share(id);
            if let Some(view) = self.navigation.parked_view_mut(reference) {
                view.companion_view().set_tree_share(share);
                if let Some(entries) = view.entry_window() {
                    entries.dirty |= super::entry_view::ENTRY_GEOMETRY;
                    self.frame.optional_dirty |= PREVIEW_READY_DIRTY;
                }
                view.fit_parked(rect.width, rect.height.saturating_add(1));
            }
        }
        self.frame.display.requested = requested;
        self.frame.display.minibuffer_applied = applied;
        self.apply_tree_share();
        self.frame.display.requested
    }

    /// Settle the windows before a command runs: bring the selected
    /// document's link preview up to date with whether an overlay covers it,
    /// lay the windows out again when a panel changed, give the selected view
    /// its window's tree width, and fit that view to its allocation. The loop
    /// runs this each turn; the `M-x` palette runs it before dispatching its
    /// chosen command, so that command sees the windows its key would.
    pub(super) fn settle_windows(&mut self) {
        if self.navigation.source_view.is_none() && self.navigation.app.link_preview.is_some() {
            self.frame.display.redraw |= self.navigation.app.poll_link_preview(
                !self.frame.input.overlay.is_none(),
                self.frame.display.frame_rate.interval(),
            );
        }
        self.reconcile_window_panels();
        // A view newly shown in the window takes its kept tree width.
        self.apply_tree_share();
        if preparation::fit_active_view(
            self.frame.display.requested,
            &mut self.navigation.app,
            self.navigation.source_view.as_mut(),
            &mut self.navigation.stage_rx,
        ) {
            self.frame.input.burst = 0;
            self.frame.display.redraw.request();
        }
    }

    /// Panel changes refit the same frame tree before drawing or readiness
    /// admission, so every painted body remains covered by its producer fit.
    fn reconcile_window_panels(&mut self) {
        let display = &self.frame.display;
        let local = self.navigation.window().frame_layout();
        let panel_rows = local
            .panel_rows_for_height(display.requested.height)
            .min(display.surface.height.saturating_sub(2));
        let bottom = display
            .leaves
            .iter()
            .map(|(_, rect)| rect.y + rect.height)
            .max();
        let extra = window::ResponsivePolicy::minibuffer_extra_fit(
            display.surface.height,
            panel_rows,
            display.minibuffer_extra,
        );
        let expected = display
            .surface
            .height
            .saturating_sub(1 + panel_rows + extra)
            .max(usize::from(display.surface.height > 1));
        if bottom != Some(expected) {
            self.lay_out_windows(display.surface);
            self.frame.display.canvas.positions.failed();
            self.frame.display.redraw.request();
        }
    }

    /// Size the frame's minibuffer to the rows its input wrapped to in the
    /// frame just composed, at most a quarter of the frame's height as with
    /// Emacs's default `max-mini-window-height`; one row when no prompt was
    /// drawn. The frame owns the rows; `refit_for_minibuffer` gives them to
    /// or takes them back from the windows above. True when the windows were
    /// laid out again, so the frame must be composed again before it is
    /// shown (C1149).
    pub(super) fn reconcile_minibuffer_rows(&mut self) -> bool {
        let surface = self.frame.display.surface;
        let extra = self
            .frame
            .display
            .canvas
            .minibuffer_rows()
            .min(window::ResponsivePolicy::max_minibuffer_rows(
                surface.height,
            ))
            .saturating_sub(1);
        if self.frame.display.minibuffer_extra == extra {
            return false;
        }
        self.frame.display.minibuffer_extra = extra;
        self.refit_for_minibuffer();
        self.frame.display.redraw.request();
        true
    }

    /// The one refit after the minibuffer's rows change: the frame tree lays
    /// its windows out again with the rows above the echo row reserved, the
    /// selected view is fitted to its shorter allocation (which keeps point
    /// visible, as every fit does), and an overlay laid out on the frame
    /// surface is fitted to the rows left above the minibuffer.
    fn refit_for_minibuffer(&mut self) {
        self.lay_out_windows(self.frame.display.surface);
        self.frame.display.canvas.positions.failed();
        preparation::fit_active_view(
            self.frame.display.requested,
            &mut self.navigation.app,
            self.navigation.source_view.as_mut(),
            &mut self.navigation.stage_rx,
        );
        let interval = self.frame.display.frame_rate.interval();
        let surface = self.frame.display.minibuffer_surface();
        if let Some(work) = self.frame.input.overlay.background_work_mut() {
            work.fit(surface, interval);
        }
    }

    /// Give the selected window's view the tree width its window keeps, as
    /// for a view newly shown in it; the loop's fit then lays it out.
    pub(super) fn apply_tree_share(&mut self) {
        let share = self
            .frame
            .selection
            .tree_share(self.frame.selection.selected());
        self.navigation.selected_view_mut().set_tree_share(share);
    }

    /// Whether the selected view needs fitting to its allocation.
    fn selected_needs_fit(&self) -> bool {
        self.navigation.window().fitted()
            != (
                self.frame.display.requested.width,
                self.frame.display.requested.height,
            )
    }

    /// The one focus transition between content windows: the old window's
    /// prefix and which-key go, its state parks with its own view, and the
    /// target's state becomes live.
    pub(super) fn select_window(&mut self, target: window::WindowId) -> bool {
        // A search open in the selected window keeps it selected until the
        // search ends; its keys cannot reach the window commands either.
        if target == self.frame.selection.selected()
            || !self.frame.selection.windows().contains(target)
            || self
                .navigation
                .input_mode()
                .is_some_and(|mode| mode != keymap::Mode::Tree)
        {
            return false;
        }
        // Focus moves: no link stays hovered, in the window focus leaves or
        // the one it enters, until the pointer moves again.
        self.pointer_left();
        self.clear_other_hover();
        if !self.navigation.select_parked(self.reference(target)) {
            return false;
        }
        select_input_window(
            &mut self.frame.selection,
            window::MouseTarget::Window(target),
            &mut self.frame.input.keymap,
            &mut self.frame.input.input_deadline,
            &mut self.frame.input.which_key_visible,
        );
        self.frame.input.wheel_window = None;
        // Selecting a window is not opening its file.
        self.frame.echo.last_path = Some(self.navigation.current_path.clone());
        self.lay_out_windows(self.frame.display.surface);
        self.frame.display.redraw.request();
        true
    }

    /// `C-x 2`, `C-x 3`, `C-x o`, `C-x 0`, `C-x 1` and `C-x +`.
    pub(super) fn run_window_command(&mut self, command: ViewCommand) -> WindowChange {
        let selected = self.frame.selection.selected();
        let changed = match command {
            ViewCommand::SplitWindowBelow => self.split_window(window::Axis::Rows),
            ViewCommand::SplitWindowRight => self.split_window_right(),
            ViewCommand::OtherWindow => {
                let next = self.frame.selection.windows().next(selected);
                next.is_some_and(|next| self.select_window(next))
            }
            ViewCommand::DeleteWindow => self.delete_selected_window(false),
            ViewCommand::BalanceWindows => {
                if self.frame.selection.windows().len() < 2 {
                    self.navigation
                        .echo("Only one window; nothing to balance".to_owned());
                    false
                } else {
                    self.frame.selection.balance_windows();
                    self.lay_out_windows(self.frame.display.surface);
                    true
                }
            }
            ViewCommand::EnlargeWindow => self.resize_window(window::Axis::Rows, 1),
            ViewCommand::ShrinkWindow => self.resize_window(window::Axis::Rows, -1),
            ViewCommand::ShrinkWindowHorizontally => self.resize_window(window::Axis::Columns, -1),
            ViewCommand::EnlargeWindowHorizontally => self.resize_window(window::Axis::Columns, 1),
            ViewCommand::ShrinkWindowIfLargerThanBuffer => self.shrink_window_to_buffer(),
            ViewCommand::MouseDragVerticalLine | ViewCommand::MouseDragModeLine => {
                // From `M-x` or a key there is no divider to drag.
                self.navigation
                    .echo("Drag the divider between two windows with the mouse".to_owned());
                false
            }
            ViewCommand::DeleteOtherWindows => {
                let others: Vec<_> = self
                    .frame
                    .selection
                    .windows()
                    .windows()
                    .filter(|id| *id != selected)
                    .collect();
                for id in &others {
                    self.navigation.delete_parked(self.reference(*id), false);
                    self.frame.input.keymap.forget_window(*id);
                }
                self.frame.selection.delete_other_windows();
                self.frame.display.accepted_parked.clear();
                self.lay_out_windows(self.frame.display.surface);
                !others.is_empty()
            }
            _ => false,
        };
        self.frame.display.redraw.request();
        if changed && self.selected_needs_fit() {
            WindowChange::Refit
        } else {
            WindowChange::None
        }
    }

    /// Resize the selected window against its nearest containing split.
    /// Tree geometry owns ratios and clamps; the ordinary fit path preserves views.
    /// The leaves are laid out again first: a command run from `M-x` arrives
    /// after its panel closed, while the leaves still reserve the panel's rows.
    fn resize_window(&mut self, axis: window::Axis, delta: isize) -> bool {
        self.lay_out_windows(self.frame.display.surface);
        let root = self.window_root();
        if !self.frame.selection.resize_selected(root, axis, delta) {
            self.navigation
                .echo("Window cannot resize further in that direction".to_owned());
            return false;
        }
        self.lay_out_windows(self.frame.display.surface);
        self.frame.display.canvas.positions.failed();
        true
    }

    fn window_root(&self) -> canvas::Rect {
        canvas::Rect {
            x: 0,
            y: 0,
            width: self.frame.display.surface.width,
            height: self
                .frame
                .display
                .leaves
                .iter()
                .map(|(_, rect)| rect.y + rect.height)
                .max()
                .unwrap_or(0),
        }
    }

    fn shrink_window_to_buffer(&mut self) -> bool {
        let view = self.navigation.window();
        let rows = view.window_rows();
        let unused = rows
            .height
            .saturating_sub(rows.end.saturating_sub(rows.start).max(1));
        if unused == 0 {
            return false;
        }
        self.resize_window(
            window::Axis::Rows,
            -(unused.min(isize::MAX as usize) as isize),
        )
    }

    fn split_window_right(&mut self) -> bool {
        self.split_window(window::Axis::Columns)
    }

    fn split_window(&mut self, axis: window::Axis) -> bool {
        let surface = self.frame.display.surface;
        if !self.navigation.permits_split() {
            self.navigation
                .echo("This launcher cannot be split into another window".to_owned());
            return false;
        }
        let Some((_, rect)) = self
            .frame
            .display
            .leaves
            .iter()
            .find(|(id, _)| *id == self.frame.selection.selected())
            .copied()
        else {
            return false;
        };
        // A suspended subtree must be restored before adding another leaf.
        if self.frame.display.leaves.len() != self.frame.selection.windows().len() {
            self.navigation
                .echo("Frame too small to split hidden windows".to_owned());
            return false;
        }
        if !self.frame.selection.can_split_rect(axis, rect) {
            self.navigation.echo(
                if rect.width < self.frame.selection.split_minimum(axis).width {
                    "Window too narrow to split"
                } else {
                    "Window too short to split"
                }
                .to_owned(),
            );
            return false;
        }
        let Some(new) = self.frame.selection.split_selected(axis) else {
            return false;
        };
        self.lay_out_windows(surface);
        let size = self
            .frame
            .display
            .leaves
            .iter()
            .find(|(id, _)| *id == new)
            .map_or(surface, |(_, rect)| ScreenSize {
                width: rect.width,
                height: rect.height + 1,
            });
        if !self
            .navigation
            .split_window(self.reference(new), size.width, size.height)
        {
            self.frame.selection.delete_window(new);
            self.lay_out_windows(surface);
            self.navigation
                .echo("This buffer cannot be shown in two windows".to_owned());
            return false;
        }
        self.frame.input.keymap.cancel();
        true
    }

    /// Place an accepted link in the existing peer, or attach one through the
    /// ordinary split contract. A refused split leaves the origin selected.
    pub(super) fn select_other_for_link(&mut self) -> bool {
        let selected = self.frame.selection.selected();
        let other = self.frame.selection.windows().next(selected);
        if let Some(other) = other.filter(|other| *other != selected) {
            return self.select_window(other);
        }
        if !self.split_window_right() {
            return false;
        }
        self.frame
            .selection
            .windows()
            .next(selected)
            .is_some_and(|other| self.select_window(other))
    }

    /// Delete the selected window and select the next one. With `kill`, as
    /// `q` on a window's last buffer, its buffer is killed unless another
    /// window shows it. The sole window is never deleted.
    pub(super) fn delete_selected_window(&mut self, kill: bool) -> bool {
        let old = self.frame.selection.selected();
        let Some(next) = self
            .frame
            .selection
            .windows()
            .next(old)
            .filter(|next| *next != old)
        else {
            self.navigation
                .echo("Attempt to delete minibuffer or sole ordinary window".to_owned());
            return false;
        };
        if !self.select_window(next) {
            return false;
        }
        self.navigation.delete_parked(self.reference(old), kill);
        self.frame.input.keymap.forget_window(old);
        self.frame.selection.delete_window(old);
        self.frame.display.accepted_parked.clear();
        self.lay_out_windows(self.frame.display.surface);
        true
    }
}

/// Complete-frame operations borrow only their navigation producers.
impl FrameRuntime {
    /// Every live window of the frame in tree order, including windows a
    /// narrow terminal suspends.
    pub(super) fn window_order(&self) -> impl Iterator<Item = window::WindowRef> + '_ {
        self.selection
            .windows()
            .windows()
            .map(|window| self.reference(window))
    }

    /// Compose existing owner clocks without changing their polling phase.
    /// Work armed after its early adoption point cannot wait for another key.
    pub(super) fn early_work_pending(&self) -> bool {
        self.optional_dirty & FILE_SUBSCRIPTION_DIRTY != 0
    }

    pub(super) fn readiness_deadline(
        &self,
        navigation: &mut Navigation,
        quit_wait: &QuitWait,
        frontend: Option<&frontend::Service>,
        mode_updates_allowed: bool,
    ) -> Option<(Instant, &'static str, crate::event_trace::EventClass)> {
        use crate::event_trace::EventClass::{Animation, Interaction};
        let due = [
            (self.optional_deadline, "optional-work", Interaction),
            (navigation.landing_deadline(), "landing-pulse", Animation),
            (
                self.display.initial_resource.deadline(),
                "initial-resource",
                Interaction,
            ),
            // A shutdown whose quit waits for pending saves, or whose wait
            // failed, leaves the quit wait's own deadline in charge.
            (
                frontend
                    .filter(|service| !(service.shutdown_ready() && quit_wait.waiting_or_failed()))
                    .and_then(frontend::Service::readiness_deadline),
                "socket-readiness",
                Interaction,
            ),
            (
                self.echo.pulse.as_ref().map(LinkPulse::next_deadline),
                "echo-pulse",
                Animation,
            ),
            (navigation.header().due(), "header-hold", Animation),
            (
                mode_updates_allowed
                    .then_some(navigation.mode_poll_due)
                    .flatten(),
                "mode-update",
                Interaction,
            ),
            (self.input.overlay.due(), "overlay-deadline", Animation),
            (
                self.point_information.due(),
                "point-information",
                Interaction,
            ),
        ]
        .into_iter()
        .filter_map(|(at, reason, class)| at.map(|at| (at, reason, class)))
        .min_by_key(|(at, _, _)| *at);
        // Only a strictly earlier quit wait replaces another owner's reason.
        match quit_wait.deadline() {
            Some(quit) if due.is_none_or(|(current, _, _)| quit < current) => {
                Some((quit, "quit-save-wait", Interaction))
            }
            _ => due,
        }
    }

    #[cfg(test)]
    pub(super) fn selected_column(&self) -> usize {
        let selected = self.selection.selected();
        self.display
            .leaves
            .iter()
            .find(|(id, _)| *id == selected)
            .map_or_default(|(_, rect)| rect.x)
    }

    pub(super) fn place_selected_layout(&self, local: window::FrameLayout) -> window::FrameLayout {
        let selected = self.selection.selected();
        // The selected window's view names that window; a view that names
        // another would route this window's input there (C675).
        debug_assert_eq!(local.window, selected, "the selected view names its window");
        let frame = local
            .with_frame_surface(self.display.surface)
            .grow_minibuffer(self.display.minibuffer_applied);
        let Some((_, rect)) = self.display.leaves.iter().find(|(id, _)| *id == selected) else {
            return frame;
        };
        local.placed_window(*rect, frame)
    }

    pub(super) fn stage_other_entry_rows(&mut self, navigation: &mut Navigation) {
        for index in 0..self.display.others.len() {
            let layout = self.display.others[index];
            let reference = self.reference(layout.window);
            let Ok(peer) = navigation.attached_window_mut(reference) else {
                continue;
            };
            let runtime = peer.runtime();
            if peer.view.view().has_auxiliary_paint() {
                peer.view
                    .view_mut()
                    .stage_auxiliary_paint(runtime.buffer, layout);
            }
            if let Some(entries) = peer.view.entry_window() {
                entry_pointer::stage_window(entries, runtime, layout);
            }
        }
    }

    pub(super) fn commit_other_entry_rows(
        &mut self,
        navigation: &mut Navigation,
        serial: Option<u64>,
        at: Option<Instant>,
    ) {
        for index in 0..self.display.others.len() {
            let layout = self.display.others[index];
            let reference = self.reference(layout.window);
            let Ok(peer) = navigation.attached_window_mut(reference) else {
                continue;
            };
            peer.view.view_mut().commit_tree_paint(serial.is_some());
            // A covered companion still has an owner: committing without a
            // staged paint revokes its old hits through the ordinary path.
            if peer.view.view().has_auxiliary_paint() {
                peer.view.view_mut().commit_auxiliary_paint(serial, at);
            }
            if let Some(entries) = peer.view.entry_window() {
                entry_pointer::commit_window(entries, serial);
                entries.commit_preview_paint_at(serial, at);
            }
        }
    }

    pub(super) fn plan_other_windows(
        &mut self,
        navigation: &Navigation,
        layout: window::FrameLayout,
    ) {
        let mut count = 0;
        let mut changed = false;
        let selected = self.selection.selected();
        let selected_rect = self
            .display
            .leaves
            .iter()
            .find(|(id, _)| *id == selected)
            .map(|(_, rect)| *rect);
        for &(id, rect) in &self.display.leaves {
            if id == selected {
                continue;
            }
            let Some(view) = navigation.parked_view(self.reference(id)) else {
                continue;
            };
            let mut placed = view.frame_layout().placed_window(rect, layout);
            if selected_rect
                .is_some_and(|selected| selected.y == rect.y && selected.height == rect.height)
            {
                placed = placed.sharing_rows(layout);
            }
            placed.active = false;
            placed.window = id;
            if let Some(previous) = self.display.others.get_mut(count) {
                changed |= previous.window != placed.window || previous.frame != placed.frame;
                *previous = placed;
            } else {
                changed = true;
                self.display.others.push(placed);
            }
            count += 1;
        }
        changed |= self.display.others.len() != count;
        self.display.others.truncate(count);
        if changed {
            self.optional_dirty |= FILE_SUBSCRIPTION_DIRTY;
        }
    }

    pub(super) fn hide_other_windows(&mut self) {
        if !self.display.others.is_empty() {
            self.optional_dirty |= FILE_SUBSCRIPTION_DIRTY;
            self.display.others.clear();
        }
    }
    #[cfg(test)]
    pub(super) fn draw_other_windows(
        &mut self,
        navigation: &mut Navigation,
        layout: window::FrameLayout,
    ) -> io::Result<()> {
        self.plan_other_windows(navigation, layout);
        self.draw_planned_other_windows(navigation, layout)
    }
    pub(super) fn draw_planned_other_windows(
        &mut self,
        navigation: &mut Navigation,
        layout: window::FrameLayout,
    ) -> io::Result<()> {
        let positions = self.display.canvas.positions.buffer.take();
        for index in 0..self.display.others.len() {
            let placed = self.display.others[index];
            let reference = self.reference(placed.window);
            let Ok(peer) = navigation.attached_window_mut(reference) else {
                continue;
            };
            self.display.canvas.positions.buffer = Some(peer.runtime().buffer);
            peer.view
                .view_mut()
                .draw_window(&mut self.display.canvas, placed)?;
        }
        self.display.canvas.positions.buffer = positions;
        // Dividers own their column through each window's modeline. The
        // one dragged, or else the one under the pointer, is highlighted.
        let hot_line = self
            .input
            .drag
            .as_ref()
            .and_then(FrameDrag::divider)
            .map(|drag| drag.line)
            .or(self.input.divider_hover);
        for index in 0..self.display.dividers.len() {
            let divider = self.display.dividers[index];
            let hot = match hot_line {
                Some(window::MouseTarget::VerticalLine(id)) => {
                    self.display.leaves.iter().any(|(owner, rect)| {
                        *owner == id
                            && rect.x + rect.width == divider.x
                            && rect.y < divider.y + divider.height
                            && divider.y < rect.y + rect.height
                    })
                }
                _ => false,
            };
            if !self.display.canvas.plan_chrome(
                layout,
                super::cell_map::PaintRole::Divider,
                divider,
                Some(u64::from(hot)),
            ) {
                continue;
            }
            window::draw_vertical_line(
                &mut self.display.canvas,
                divider,
                if hot {
                    &faces::VERTICAL_BORDER_HIGHLIGHT
                } else {
                    &faces::VERTICAL_BORDER
                },
            );
            // Each adjacent leaf supplies its header background. Modelines
            // stay inside their leaf and never cover the divider column.
            for placed in std::iter::once(&layout).chain(self.display.others.iter()) {
                if let Some(patch) = window::divider_header_patch(placed, divider) {
                    self.display.canvas.region(patch).patch(
                        0,
                        0,
                        patch.width,
                        canvas::Patch::face(&faces::HEADER),
                    );
                }
            }
        }
        if let Some(window::MouseTarget::HorizontalLine(id)) = hot_line
            && let Some(placed) = std::iter::once(&layout)
                .chain(self.display.others.iter())
                .find(|placed| placed.window == id)
        {
            let rect = placed.rects.modeline;
            let mut region = self.display.canvas.region(rect);
            region.patch(
                0,
                0,
                rect.width,
                canvas::Patch::face(&faces::VERTICAL_BORDER_HIGHLIGHT),
            );
        }
        Ok(())
    }

    pub(super) fn commit_parked_link_witnesses(&mut self, navigation: &Navigation) {
        self.display.accepted_parked.clear();
        for layout in &self.display.others {
            let reference = self.reference(layout.window);
            if let Some(peer) = navigation.parked_window(reference) {
                let runtime = peer.runtime();
                self.display
                    .accepted_parked
                    .push((runtime, peer.view.position_witness(runtime.buffer, *layout)));
            }
        }
    }

    #[cfg(test)]
    pub(super) fn take_presented_link(
        &mut self,
        navigation: &Navigation,
        layout: window::FrameLayout,
    ) -> Option<buffer::SelectedLink> {
        match self.take_presented_pointer(navigation, layout) {
            Some(PresentedPointer::Link(link)) => Some(link),
            _ => None,
        }
    }
    pub(super) fn take_presented_pointer(
        &mut self,
        navigation: &Navigation,
        layout: window::FrameLayout,
    ) -> Option<PresentedPointer> {
        self.input.replay_after_present.as_ref()?;
        if matches!(
            self.input.replay_after_present,
            Some(ReplayAfterPresent::Press(_))
        ) && self.input.deferred_event.is_some()
        {
            return None;
        }
        match self.input.replay_after_present.take()? {
            ReplayAfterPresent::Press(event) => {
                self.input.deferred_event = Some(InputEvent::synthetic(event));
                None
            }
            ReplayAfterPresent::Drag => {
                matches!(self.input.drag.as_ref(), Some(FrameDrag::Region(drag))
                    if drag.reveal_pending && drag.witness(navigation, layout)
                        .is_some_and(|witness| self.display.canvas.positions.current(&witness)))
                .then_some(PresentedPointer::Drag)
            }
            ReplayAfterPresent::Link(press) => {
                if !self.input.overlay.is_none()
                    || navigation.selected_window_ref() != press.origin
                    || navigation
                        .displayed_identity
                        .as_ref()
                        .and_then(|id| id.runtime())
                        != Some(press.runtime)
                {
                    return None;
                }
                let witness = navigation.position_witness(layout)?;
                (witness == press.witness && self.display.canvas.positions.current(&witness))
                    .then_some(PresentedPointer::Link(press.link))
            }
        }
    }

    fn reference(&self, window: window::WindowId) -> window::WindowRef {
        window::WindowRef {
            frame: self.selection.id(),
            window,
        }
    }
}

#[cfg(test)]
pub(super) mod tests;
#[cfg(test)]
pub(in crate::tui) use tests::{Fixture, rust_session, session, session_around, show};
