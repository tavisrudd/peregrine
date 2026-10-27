//! Session and frame interaction ownership for the existing terminal loop.
//! Window search and message intents remain on their views; one frame owns
//! presentation, minibuffer dispatch and the echo line composed from those intents.
use super::interaction_input::InputEvent;
use super::*;

#[cfg(test)]
use super::frame_echo::draw_minibuffer_prompt;
pub(super) use super::frame_echo::FrameEcho;

pub(super) struct SessionRuntime {
    pub editor: super::external::editor::Controller,
    pub navigation_defaults: std::sync::Arc<crate::resource::NavigationContext>,
    pub navigation: Navigation,
    pub frontend: Option<frontend::Service>,
    pub messages: MessageLog,
    pub file_monitor: file_monitor::FileMonitor,
    pub frame: FrameRuntime,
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
pub(super) struct FrameInput {
    pub overlay: Overlay,
    /// An `M-.` search still running before its picker shows; a unique
    /// result is followed without the picker drawing.
    pub xref_pending: Option<super::XrefPicker>,
    pub keymap: Keymap,
    pub(super) last_admitted_command: Option<ViewCommand>,
    pub(super) snapshot_refresh_pending: bool,
    pub which_key_due: Option<Instant>,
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
    pub divider_drag: Option<DividerDrag>,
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

    /// Command identity, rather than raw keys or timers, owns repeat sequences.
    pub(super) fn admit_command(&mut self, command: ViewCommand) -> bool {
        Self::admit_command_to(
            &mut self.last_admitted_command,
            &mut self.interaction_timing,
            command,
        )
    }

    /// Split field borrowing keeps an overlay's owner borrowed during admission.
    pub(super) fn admit_command_to(
        previous: &mut Option<ViewCommand>,
        timing: &mut interaction_timing::Tracker,
        command: ViewCommand,
    ) -> bool {
        if super::interaction_context::is_statistics_command(command.identity()) {
            timing.exclude_statistics_command();
        }
        let repeated = *previous == Some(command);
        *previous = Some(command);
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
        if ready && !self.has_deferred_input() {
            if let Some(event) = self.typeahead.pop_front() {
                self.deferred_event = Some(event);
                return true;
            }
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
        if self.deferred_event.is_none() {
            let command = self.deferred_command.take()?;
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
            KeyResolution::Command(command)
        } else {
            let resolution = self.keymap.feed(key);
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

pub(super) struct FrameDisplay {
    pub initial_resource: InitialResource,
    /// When a visible window first needed styling. The frame publishes all
    /// visible windows together, so they share one hold clock.
    pub styling_hold_since: Option<Instant>,
    /// The terminal: the frame's whole surface.
    pub surface: ScreenSize,
    /// The selected window's allocation, which every view sizing reads.
    pub requested: ScreenSize,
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
    pub redraw: bool,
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
}

pub(super) enum ReplayAfterPresent {
    Press(Event),
    Link(AcceptedLinkPress),
}

pub(super) struct AcceptedLinkPress {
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

impl FrameDisplay {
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
    /// Admit and retain the pre-mutation owner in one boundary. Pointer adapters
    /// use this before changing focus or accepting an outline destination.
    pub(super) fn admit_owned_command(&mut self, command: ViewCommand) -> bool {
        let repeated = self.frame.input.admit_command(command);
        super::pointer_context::owner(
            self.navigation.major_mode(),
            self.navigation.telemetry_path(),
        );
        super::interaction_context::command(command, self.navigation.telemetry_path());
        repeated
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

    /// `q` on a window's last buffer in a split: delete the window and kill
    /// its buffer unless another window shows it.
    pub(super) fn quit_window(&mut self) -> WindowChange {
        let deleted = self.delete_selected_window(true);
        self.frame.display.redraw = true;
        if deleted && self.selected_needs_fit() {
            WindowChange::Refit
        } else {
            WindowChange::None
        }
    }

    /// Activate the maps of the focused window's major and minor modes, or
    /// of the open overlay, before the keymap reads input.
    pub(super) fn activate_key_modes(&mut self) {
        let selected = self.frame.selection.selected();
        let navigation = &self.navigation;
        self.frame.input.keymap.set_modes(
            navigation.major_mode(),
            &with_buffer_minor_modes(
                active_minor_modes(&self.frame.selection, &self.frame.input.overlay, |window| {
                    (window == selected)
                        .then(|| window_minor_mode(navigation))
                        .flatten()
                }),
                survey::active(navigation),
                navigation.primary.selection_session.is_some(),
                navigation.card_metadata().is_some(),
                navigation.source_view.is_none() && navigation.app.explicit_preview(),
            ),
            &[],
        );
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
            self.frame.input.divider_drag = None;
            if self.frame.input.divider_hover.take().is_some() {
                self.frame.display.redraw = true;
            }
            return false;
        }
        // A picker or prompt opened during a drag ends it: it keeps the
        // window layout it opened with.
        if !self.frame.input.overlay.is_none() {
            self.frame.input.divider_drag = None;
        }
        if let Some(line) = self.frame.input.divider_drag.as_ref().map(|drag| drag.line) {
            super::pointer_context::route(
                self.frame.display.presented,
                self.frame.display.presenter.presented_serial(),
                line,
                mouse,
            );
        }
        if let Some(drag) = self.frame.input.divider_drag.as_mut() {
            match mouse.kind {
                MouseEventKind::Drag(MouseButton::Left) => {
                    drag.position = Some(match drag.line {
                        window::MouseTarget::HorizontalLine(_) => mouse.row as usize,
                        _ => column,
                    });
                    self.frame.display.redraw = true;
                    return true;
                }
                MouseEventKind::Up(MouseButton::Left) => {
                    drag.position = Some(match drag.line {
                        window::MouseTarget::HorizontalLine(_) => mouse.row as usize,
                        _ => column,
                    });
                    self.apply_divider_drag();
                    self.frame.input.divider_drag = None;
                    self.frame.input.divider_hover = None;
                    self.frame.display.redraw = true;
                    return true;
                }
                MouseEventKind::ScrollUp
                | MouseEventKind::ScrollDown
                | MouseEventKind::ScrollLeft
                | MouseEventKind::ScrollRight => return true,
                // The release went elsewhere (outside the terminal): the
                // drag ends where it was, and this input acts as usual.
                _ => {
                    self.apply_divider_drag();
                    self.frame.input.divider_drag = None;
                    self.frame.display.redraw = true;
                }
            }
        }
        let Some(line) = self.divider_at(column, mouse.row as usize) else {
            if self.frame.input.divider_hover.take().is_some() {
                self.frame.display.redraw = true;
            }
            return false;
        };
        // Filename chrome keeps its existing, more specific pointer binding.
        // The remaining modeline cells expose the resize boundary.
        if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
            if let window::MouseTarget::HorizontalLine(owner) = line {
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
                if let (Some(layout), Some(view)) = (placed, view) {
                    if modeline_filename_hit(
                        view,
                        layout.rects.modeline.width,
                        mouse.row as usize,
                        column.saturating_sub(layout.rects.modeline.x),
                        layout.rects.modeline.y,
                    ) {
                        return false;
                    }
                }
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
                        self.frame.input.divider_drag = Some(DividerDrag {
                            line,
                            position: None,
                        });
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
                    self.frame.display.redraw = true;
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
    pub(super) fn apply_divider_drag(&mut self) -> bool {
        if !self.frame.input.overlay.is_none() {
            self.frame.input.divider_drag = None;
        }
        let Some(drag) = self.frame.input.divider_drag.as_mut() else {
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
        self.frame.display.redraw = true;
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
            self.frame.input.admit_command(command);
            let path = if selected {
                Some(self.navigation.telemetry_path())
            } else {
                self.navigation
                    .store
                    .resource_snapshot(owner.buffer)
                    .map(|key| key.0.as_path())
            };
            if let Some(path) = path {
                super::pointer_context::owner(mode, path);
            }
            super::interaction_context::command_at(command, path);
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
                    self.frame.input.admit_command(ViewCommand::InspectAction);
                    super::interaction_context::command(
                        ViewCommand::InspectAction,
                        self.navigation.telemetry_path(),
                    );
                    self.frame.display.redraw = true;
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
            self.frame.display.redraw = true;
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
        self.frame.display.redraw = true;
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
        if let Some(runtime) = self.navigation.parked_runtime(reference) {
            if let Some(view) = self.navigation.parked_view(reference) {
                let witness = view.position_witness(runtime.buffer, other);
                if self
                    .frame
                    .display
                    .accepted_parked
                    .iter()
                    .any(|(owner, shown)| *owner == runtime && *shown == witness)
                {
                    if let Some(key) = self.navigation.store.resource_snapshot(runtime.buffer) {
                        super::pointer_context::owner(view.major_mode(), &key.0);
                    }
                }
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
                let hover = view.link_hover();
                self.frame.display.redraw |= hover.hover_link(routed.event, other, routed.target);
                self.frame.input.hover_window =
                    hover.link_hover_echo().is_some().then_some(other.window);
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
                self.frame.display.redraw = true;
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
            if self.frame.display.redraw {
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
        let view = companion_view(&mut self.navigation);
        self.frame.display.redraw |= view.pointer_window(Some(true));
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
            self.frame.display.redraw |= view.link_hover().clear_link_hover();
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
            self.frame.display.redraw = true;
        }
    }

    /// Collect finished background styling for every other visible window.
    pub(super) fn poll_other_windows(&mut self) -> bool {
        let interval = self.frame.display.frame_rate.interval();
        let selected = self.frame.selection.selected();
        let mut changed = false;
        for index in 0..self.frame.display.leaves.len() {
            let (id, _) = self.frame.display.leaves[index];
            if id == selected {
                continue;
            }
            let reference = self.reference(id);
            if let Ok(peer) = self.navigation.attached_window_mut(reference) {
                changed |= peer.view.poll_background(interval);
                if let Some(entries) = peer.view.entry_window() {
                    changed |= entries.poll_selection(peer.state.selection_session.as_mut());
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
                if self.frame.optional_dirty & PREVIEW_READY_DIRTY != 0 {
                    if let Some(entries) = view.entry_window() {
                        entries.dirty |= super::entry_view::ENTRY_DELIVERY;
                    }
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
        let requested = self.frame.selection.layout_with_panel(
            surface,
            panel,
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
        self.apply_tree_share();
        self.frame.display.requested
    }

    /// Panel changes refit the same frame tree before drawing or readiness
    /// admission, so every painted body remains covered by its producer fit.
    pub(super) fn reconcile_window_panels(&mut self) {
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
        let expected = display
            .surface
            .height
            .saturating_sub(1 + panel_rows)
            .max(usize::from(display.surface.height > 1));
        if bottom != Some(expected) {
            self.lay_out_windows(display.surface);
            self.frame.display.canvas.positions.failed();
            self.frame.display.redraw = true;
        }
    }

    /// Give the selected window's view the tree width its window keeps, as
    /// for a view newly shown in it; the loop's fit then lays it out.
    pub(super) fn apply_tree_share(&mut self) {
        let share = self
            .frame
            .selection
            .tree_share(self.frame.selection.selected());
        companion_view(&mut self.navigation).set_tree_share(share);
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
            &mut self.frame.input.which_key_due,
            &mut self.frame.input.which_key_visible,
        );
        self.frame.input.wheel_window = None;
        // Selecting a window is not opening its file.
        self.frame.echo.last_path = Some(self.navigation.current_path.clone());
        self.lay_out_windows(self.frame.display.surface);
        self.frame.display.redraw = true;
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
        self.frame.display.redraw = true;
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
        frontend: Option<&frontend::Service>,
        mode_updates_allowed: bool,
    ) -> Option<(Instant, &'static str, crate::event_trace::EventClass)> {
        use crate::event_trace::EventClass::{Animation, Interaction};
        [
            (self.optional_deadline, "optional-work", Interaction),
            (navigation.landing_deadline(), "landing-pulse", Animation),
            (
                self.display.initial_resource.deadline(),
                "initial-resource",
                Interaction,
            ),
            (
                frontend.and_then(frontend::Service::readiness_deadline),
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
        .min_by_key(|(at, _, _)| *at)
    }

    #[cfg(test)]
    pub(super) fn selected_column(&self) -> usize {
        let selected = self.selection.selected();
        self.display
            .leaves
            .iter()
            .find(|(id, _)| *id == selected)
            .map_or(0, |(_, rect)| rect.x)
    }

    pub(super) fn place_selected_layout(&self, local: window::FrameLayout) -> window::FrameLayout {
        let selected = self.selection.selected();
        // The selected window's view names that window; a view that names
        // another would route this window's input there (C675).
        debug_assert_eq!(local.window, selected, "the selected view names its window");
        let Some((_, rect)) = self.display.leaves.iter().find(|(id, _)| *id == selected) else {
            return local.with_frame_surface(self.display.surface);
        };
        local.placed_window(*rect, local.with_frame_surface(self.display.surface))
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
            peer.view.draw_in(&mut self.display.canvas, placed)?;
        }
        self.display.canvas.positions.buffer = positions;
        // Dividers own their column through each window's modeline. The
        // one dragged, or else the one under the pointer, is highlighted.
        let hot_line = self
            .input
            .divider_drag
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
        if let Some(window::MouseTarget::HorizontalLine(id)) = hot_line {
            if let Some(placed) = std::iter::once(&layout)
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

    pub(super) fn take_presented_link(
        &mut self,
        navigation: &Navigation,
        layout: window::FrameLayout,
    ) -> Option<buffer::SelectedLink> {
        if !matches!(
            self.input.replay_after_present.as_ref(),
            Some(ReplayAfterPresent::Link(_))
        ) {
            return None;
        }
        let Some(ReplayAfterPresent::Link(press)) = self.input.replay_after_present.take() else {
            unreachable!("the replay kind was checked above")
        };
        if !self.input.overlay.is_none()
            || navigation.selected_window_ref() != press.origin
            || navigation
                .displayed_identity
                .as_ref()
                .and_then(|identity| identity.runtime())
                != Some(press.runtime)
        {
            return None;
        }
        let witness = navigation.position_witness(layout)?;
        (witness == press.witness && self.display.canvas.positions.current(&witness))
            .then_some(press.link)
    }

    fn reference(&self, window: window::WindowId) -> window::WindowRef {
        window::WindowRef {
            frame: self.selection.id(),
            window,
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn prefix_help_delay_does_not_hold_keymap_activation_completion() {
        let fixture = Fixture::new("prefix-activation-timing");
        let mut runtime = session(&fixture, 100);
        assert!(!super::super::interaction_readiness::task_pending(&runtime));
        let key = KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE);
        assert_eq!(
            runtime.frame.input.resolve_key(key, false),
            KeyResolution::Prefix
        );
        let due = Instant::now() + super::super::WHICH_KEY_DELAY;
        runtime.frame.input.which_key_due = Some(due);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                assert!(!super::super::interaction_readiness::task_pending(&runtime));
                assert!(!super::super::interaction_readiness::pending(&runtime));
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!(runtime.frame.input.which_key_due, Some(due));
        assert!(!runtime.frame.input.which_key_visible);
        // Expiry still schedules the independently observed help setup.
        runtime.frame.input.which_key_due = Some(Instant::now());
        assert!(!super::super::interaction_readiness::pending(&runtime));
    }

    #[test]
    fn stats_refresh_repeats_recenter_and_any_other_command_restarts_refresh() {
        let fixture = Fixture::new("stats-refresh-sequence");
        let mut session = session(&fixture, 100);
        let refresh = ViewCommand::RefreshInteractionStats;
        let input = &mut session.frame.input;
        assert!(!input.admit_command(refresh));
        for _ in 0..3 {
            assert!(input.admit_command(refresh));
        }
        input.admit_command(ViewCommand::ForwardChar);
        assert!(!input.admit_command(refresh));
        input.admit_command(ViewCommand::MouseFollowLink);
        assert!(!input.admit_command(refresh));
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                assert!(input.admit_command(refresh));
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn stats_refresh_holds_original_inputs_until_adoption_and_allows_interrupt() {
        let fixture = Fixture::new("stats-refresh-typeahead");
        let mut session = session(&fixture, 100);
        let input = &mut session.frame.input;
        assert!(!input.admit_command(ViewCommand::RefreshInteractionStats));
        input.snapshot_refresh_pending = true;
        input.typeahead.reserve(MAX_TYPEAHEAD);
        let event = InputEvent::observed(
            Event::Key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL)),
            super::super::interaction_statistics::Kind::Key,
            Instant::now(),
        );
        let id = event.stamp.as_ref().unwrap().id;
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            assert!(input.input_after_snapshot(event).is_none());
            assert!(!input.release_typeahead_if(!input.snapshot_refresh_pending));
        });
        assert_eq!(allocations, 0);
        assert!(!input.has_deferred_input());
        input.snapshot_refresh_pending = false; // adopted snapshot
        assert!(input.release_typeahead_if(!input.snapshot_refresh_pending));
        let mut retained = input.deferred_event.take().unwrap();
        assert_eq!(retained.stamp.as_ref().unwrap().id, id);
        assert!(retained.take_cursor_publication().is_some());
        assert!(input.admit_command(ViewCommand::RefreshInteractionStats));

        input.snapshot_refresh_pending = true;
        input.interaction_timing.snapshot_ready = true;
        input.deferred_command = Some(ViewCommand::InteractionStats);
        let cancel = InputEvent::observed(
            Event::Key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL)),
            super::super::interaction_statistics::Kind::Key,
            Instant::now(),
        );
        assert!(input.input_after_snapshot(cancel).is_some());
        assert!(!input.snapshot_refresh_pending);
        assert!(!input.interaction_timing.snapshot_ready);
        assert!(input.deferred_command.is_none());
        input.snapshot_refresh_pending = true;
        input.deferred_command = Some(ViewCommand::OtherWindow);
        assert!(input
            .input_after_snapshot(InputEvent::synthetic(Event::Key(KeyEvent::new(
                KeyCode::Char('g'),
                KeyModifiers::CONTROL
            ),)))
            .is_some());
        assert_eq!(input.deferred_command, Some(ViewCommand::OtherWindow));
    }

    #[test]
    fn native_search_command_context_keeps_the_invoking_owner() {
        for mode in [
            KeyMode::Isearch,
            KeyMode::HeadingSearch,
            KeyMode::TreeSearch,
        ] {
            let fixture = Fixture::new("native-search-command-owner");
            let mut session = session(&fixture, 100);
            match mode {
                KeyMode::Isearch => session.navigation.app.start_search(1),
                KeyMode::HeadingSearch => session.navigation.app.start_outline_search(),
                KeyMode::TreeSearch => {
                    session.navigation.app.enter_tree();
                    session
                        .navigation
                        .app
                        .named_input_command(ViewCommand::IsearchForward);
                }
                _ => unreachable!(),
            }
            for palette in [false, true, false] {
                session.frame.input.overlay = if palette {
                    Overlay::CommandPalette(CommandPalette::new(
                        &session.frame.input.keymap,
                        &crate::mode::ORG_MODE,
                    ))
                } else {
                    Overlay::None
                };
                let context = super::super::command_context(&session);
                assert_eq!(context.native_search, Some(mode));
                assert!(ViewCommand::InputStart.available(&context));
                assert!(ViewCommand::HalfPageDown.available(&context));
                assert_eq!(
                    ViewCommand::IsearchCompleteWord.available(&context),
                    mode == KeyMode::Isearch
                );
            }
        }
    }

    #[test]
    fn initial_resource_requires_installed_buffer_and_keeps_polling_allocation_free() {
        let fixture = Fixture::new("initial-resource");
        let mut session = session(&fixture, 100);
        let origin = session.navigation.selected_id.unwrap();
        let now = Instant::now();
        let mut initial = InitialResource::waiting(origin, now);
        assert_eq!(initial.deadline(), Some(now + Duration::from_secs(10)));
        initial.observe(None);
        initial.observe(Some(origin));
        assert!(initial.pending());
        initial.initialized();
        assert!(initial.pending());
        assert_eq!(initial.deadline(), None);

        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..1000 {
                initial.observe(Some(origin));
                assert!(initial.pending());
                assert!(initial.deadline().is_none());
            }
        });
        assert_eq!(allocations, 0);

        show(&mut session, &fixture, "b.org");
        assert_ne!(session.navigation.selected_id, Some(origin));
        initial.observe(session.navigation.selected_id);
        assert!(!initial.pending());
        initial.observe(Some(origin));
        assert!(!initial.pending());
        assert!(!InitialResource::default().pending());
    }

    #[test]
    fn frame_minibuffer_prioritizes_query_and_cursor_over_echo() {
        for width in [0, 1, 2, 7, 8, 12, 54, 100] {
            for query in [
                "",
                "λ界",
                "a long query that exceeds the available minibuffer columns",
            ] {
                for cursor_byte in [0, query.len()] {
                    let mut canvas = Canvas::new(width + 6, 6);
                    let rect = canvas::Rect {
                        x: 3,
                        y: 5,
                        width,
                        height: 1,
                    };
                    let prompt = window::MinibufferPrompt {
                        label: "Search: ",
                        query,
                        cursor_byte,
                        label_face: faces::DIRECTORY_SEARCH_PROMPT,
                        suppressed_attrs: ov_render::Face::UNDERLINE,
                    };
                    draw_minibuffer_prompt(
                        &mut canvas,
                        rect,
                        prompt,
                        Some(window::MinibufferNotice::echo("echo")),
                    );
                    assert!(canvas.row(5)[..3]
                        .iter()
                        .all(|cell| cell.glyph == u32::from(' ')));
                    assert!(canvas.row(5)[3 + width..]
                        .iter()
                        .all(|cell| cell.glyph == u32::from(' ')));
                    assert!(canvas
                        .row(5)
                        .iter()
                        .all(|cell| cell.attrs & ov_render::Face::UNDERLINE == 0));
                    if width > 0 {
                        let cursor = canvas.style_of(&faces::MINIBUFFER_CURSOR);
                        assert!(
                            canvas.row(5)[3..3 + width]
                                .iter()
                                .any(|cell| cell.bg == cursor.bg),
                            "width {width}, query {query:?}"
                        );
                    }
                }
            }
        }
        let mut canvas = Canvas::new(54, 3);
        let rect = canvas::Rect {
            x: 0,
            y: 2,
            width: 54,
            height: 1,
        };
        let mut prompt = window::MinibufferPrompt {
            label: "Search: ",
            query: "λ界",
            cursor_byte: "λ界".len(),
            label_face: faces::DIRECTORY_SEARCH_PROMPT,
            suppressed_attrs: ov_render::Face::UNDERLINE,
        };
        draw_minibuffer_prompt(
            &mut canvas,
            rect,
            prompt,
            Some(window::MinibufferNotice::echo("echo")),
        );
        assert!(canvas.row_text(2).contains("Search: λ界   echo"));
        prompt.query =
            "this query fills the minibuffer and must keep its cursor visible at the end";
        prompt.cursor_byte = prompt.query.len();
        draw_minibuffer_prompt(
            &mut canvas,
            rect,
            prompt,
            Some(window::MinibufferNotice::echo("echo")),
        );
        assert!(!canvas.row_text(2).contains("echo"));
        let mut draw = || {
            draw_minibuffer_prompt(
                &mut canvas,
                rect,
                prompt,
                Some(window::MinibufferNotice::echo("echo")),
            )
        };
        draw();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..20 {
                draw();
            }
        });
        assert_eq!(allocations, 0, "warm frame minibuffer draw");
    }

    #[test]
    fn directory_match_count_uses_query_gap_and_its_dim_face() {
        let mut canvas = Canvas::new(54, 3);
        let rect = canvas::Rect {
            x: 0,
            y: 2,
            width: 54,
            height: 1,
        };
        let notice = window::MinibufferNotice {
            text: "5 matches",
            query_gap: 9,
            face: faces::DIRECTORY_SEARCH_COUNT,
        };
        let prompt = window::MinibufferPrompt {
            label: "Search: ",
            query: "λ界",
            cursor_byte: "λ界".len(),
            label_face: faces::DIRECTORY_SEARCH_PROMPT,
            suppressed_attrs: 0,
        };
        draw_minibuffer_prompt(&mut canvas, rect, prompt, Some(notice));
        // The query occupies eleven columns, so the count starts ten columns
        // after the cursor cell at column eleven.
        assert_eq!(canvas.row(2)[21].glyph, u32::from('5'));
        assert!((12..21).all(|column| canvas.row(2)[column].glyph == u32::from(' ')));
        let dim = canvas.style_of(faces::DIRECTORY_SEARCH_COUNT.get());
        assert_eq!(canvas.row(2)[21].fg, dim.fg);

        let mut middle = prompt;
        middle.cursor_byte = 0;
        draw_minibuffer_prompt(&mut canvas, rect, middle, Some(notice));
        assert_eq!(canvas.row(2)[20].glyph, u32::from('5'));
        let cursor = canvas.style_of(&faces::MINIBUFFER_CURSOR);
        assert_eq!(canvas.row(2)[8].bg, cursor.bg);
        let mut draw_count = || draw_minibuffer_prompt(&mut canvas, rect, middle, Some(notice));
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..20 {
                draw_count();
            }
        });
        assert_eq!(allocations, 0, "warm directory count draw");
    }

    use super::*;
    use std::fs;
    use window::{FrameId, WindowId};

    #[test]
    fn early_cancel_is_not_replaced_by_deferred_acceptance() {
        let mut frame = frame(0, 100);
        frame.input.keymap.set_modes(
            &crate::mode::DIRECTORY_MODE,
            &[KeyMode::Minibuffer, KeyMode::EntrySearch],
            &[],
        );
        frame.input.deferred_command = Some(ViewCommand::MenuAccept);
        frame.input.deferred_event = Some(InputEvent::synthetic(Event::Key(KeyEvent::new(
            KeyCode::Null,
            KeyModifiers::NONE,
        ))));
        assert_eq!(
            frame
                .input
                .resolve_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), false),
            KeyResolution::Command(ViewCommand::BuryBuffer)
        );
        frame.input.cancel_deferred(ViewCommand::MenuAccept);
        assert!(frame.input.deferred_command.is_none());
        assert!(frame.input.deferred_event.is_none());
        for (key, expected) in [
            (
                KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE),
                ViewCommand::InputSelfInsert,
            ),
            (
                KeyEvent::new(KeyCode::Char('x'), KeyModifiers::ALT),
                ViewCommand::Execute,
            ),
            (
                KeyEvent::new(KeyCode::Char('h'), KeyModifiers::CONTROL),
                ViewCommand::Help,
            ),
        ] {
            frame.input.deferred_command = Some(ViewCommand::MenuAccept);
            frame.input.deferred_event = Some(InputEvent::synthetic(Event::Key(KeyEvent::new(
                KeyCode::Null,
                KeyModifiers::NONE,
            ))));
            // Real input cancels acceptance before overlay or focus dispatch.
            assert!(frame.input.interrupt_acceptance(&Event::Key(key), false));
            assert_eq!(
                frame.input.resolve_key(key, false),
                KeyResolution::Command(expected)
            );
            assert!(frame.input.deferred_event.is_none());
        }
        frame.input.deferred_command = Some(ViewCommand::MenuAccept);
        for event in [
            Event::Key(KeyEvent::new_with_kind(
                KeyCode::Enter,
                KeyModifiers::NONE,
                KeyEventKind::Release,
            )),
            Event::Resize(54, 30),
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::Moved,
                column: 0,
                row: 0,
                modifiers: KeyModifiers::NONE,
            }),
        ] {
            assert!(!frame.input.interrupt_acceptance(&event, false));
            assert_eq!(frame.input.deferred_command, Some(ViewCommand::MenuAccept));
        }
        assert!(!frame.input.interrupt_acceptance(
            &Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            true
        ));
        // A deferred event taken early by pacing still consumes its command.
        frame.input.deferred_command = Some(ViewCommand::BuryBuffer);
        assert_eq!(
            frame
                .input
                .resolve_key(KeyEvent::new(KeyCode::Null, KeyModifiers::NONE), true),
            KeyResolution::Command(ViewCommand::BuryBuffer)
        );
        assert!(frame.input.deferred_command.is_none());
    }

    #[test]
    fn unkeyed_continuation_keeps_held_input_and_cancels_once() {
        let mut frame = frame(0, 100);
        let held = Event::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        frame
            .input
            .typeahead
            .push_back(InputEvent::synthetic(held.clone()));
        frame.input.deferred_command = Some(ViewCommand::OtherWindow);
        assert!(frame.input.has_deferred_input());
        assert_eq!(frame.input.deferred_event, None);
        let (command, allocations) =
            crate::alloc_count::count_allocations(|| frame.input.take_unkeyed_command());
        assert_eq!(command, Some(ViewCommand::OtherWindow));
        assert_eq!(allocations, 0);
        assert_eq!(
            frame.input.typeahead.front(),
            Some(&InputEvent::synthetic(held.clone()))
        );
        assert_eq!(frame.input.take_unkeyed_command(), None);
        frame.input.deferred_command = Some(ViewCommand::MenuAccept);
        frame.input.cancel_deferred(ViewCommand::MenuAccept);
        assert!(!frame.input.has_deferred_input());
        assert_eq!(
            frame.input.typeahead.pop_front(),
            Some(InputEvent::synthetic(held))
        );

        // A genuine key remains paired until event admission consumes it.
        frame.input.deferred_command = Some(ViewCommand::OtherWindow);
        frame.input.deferred_event = Some(InputEvent::synthetic(Event::Key(KeyEvent::new(
            KeyCode::Char('o'),
            KeyModifiers::CONTROL,
        ))));
        assert_eq!(frame.input.take_unkeyed_command(), None);
        assert_eq!(frame.input.deferred_command, Some(ViewCommand::OtherWindow));
    }

    /// Frames in most tests use a 40-column window minimum, a configured
    /// value, so their geometry stays round; the default has its own tests.
    const TEST_MINIMUM: usize = 40;

    fn frame(id: usize, width: usize) -> FrameRuntime {
        frame_with_minimum(id, width, TEST_MINIMUM)
    }

    fn frame_with_minimum(id: usize, width: usize, minimum: usize) -> FrameRuntime {
        let screen = ScreenSize { width, height: 12 };
        let layout = window::FrameLayout::in_rect(
            FrameId(id),
            WindowId::FIRST,
            canvas::Rect {
                x: 0,
                y: 0,
                width,
                height: 12,
            },
            window::PanelRequest {
                active: false,
                rows: 0,
            },
            1,
        );
        let mut keymap = Keymap::document_defaults();
        keymap.set_modes(&crate::mode::ORG_MODE, &[], &[]);
        FrameRuntime {
            optional_dirty: 0,
            optional_deadline: None,
            point_information: Default::default(),
            hover_title: Default::default(),
            interaction_dump: Default::default(),
            selection: window::Frame::with_min_columns(FrameId(id), WindowId::FIRST, minimum),
            input: FrameInput {
                overlay: Overlay::None,
                xref_pending: None,
                keymap,
                last_admitted_command: None,
                snapshot_refresh_pending: false,
                which_key_due: None,
                which_key_visible: false,
                typeahead: VecDeque::new(),
                deferred_event: None,
                interaction_timing: interaction_timing::Tracker::default(),
                replay_after_present: None,
                window_wait: None,
                deferred_command: None,
                pending_search_command: None,
                pending_search_commands: VecDeque::with_capacity(MAX_TYPEAHEAD),
                executing_search_command: None,
                pending_cursor: None,
                cursor_publication: super::frame_present::CursorPublicationState::default(),
                current_cursor_publication: None,
                burst: 0,
                wheel_ramp: WheelRamp::default(),
                wheel_window: None,
                page_ramp: PageRamp::default(),
                divider_drag: None,
                divider_hover: None,
                hover_window: None,
            },
            display: FrameDisplay {
                initial_resource: InitialResource::default(),
                styling_hold_since: None,
                surface: screen,
                requested: screen,
                leaves: Vec::new(),
                dividers: Vec::new(),
                layout_stack: Vec::new(),
                others: Vec::new(),
                accepted_parked: Vec::new(),
                presented: layout,
                prefix_menu: super::which_key::Menu::default(),
                canvas: Canvas::new(width, 12),
                presenter: ScreenPresenter::default(),
                last_frame: None,
                frame_rate: super::frame_rate::FrameRate::Fps60,
                timer: FrameTimer::default(),
                redraw: false,
                ghost: false,
            },
            echo: FrameEcho {
                last_path: None,
                notice: None,
                pulse: None,
                last_position_key: None,
                position_notice: None,
                last_position_phase: 13,
                mtime_notice: None,
                last_mtime_phase: 3,
                // The capacities `bootstrap` gives the running viewer.
                position: String::with_capacity(96),
                position_label: String::with_capacity(24),
                mtime: String::with_capacity(96),
                line: String::with_capacity(256),
            },
        }
    }

    #[test]
    fn readiness_deadlines_keep_overdue_owner_work_and_allocate_nothing() {
        let fixture = Fixture::new("readiness-deadline");
        let mut session = session(&fixture, 100);
        let due = Instant::now() - Duration::from_secs(30);
        session.frame.display.initial_resource.initialize_due = Some(due);
        assert_eq!(
            session
                .frame
                .readiness_deadline(&mut session.navigation, None, false),
            Some((
                due,
                "initial-resource",
                crate::event_trace::EventClass::Interaction
            ))
        );
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                assert_eq!(
                    session
                        .frame
                        .readiness_deadline(&mut session.navigation, None, false),
                    Some((
                        due,
                        "initial-resource",
                        crate::event_trace::EventClass::Interaction
                    ))
                );
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn key_mode_activation_allocates_nothing_when_warm() {
        let fixture = Fixture::new("key-mode-activation");
        let mut session = session(&fixture, 100);
        session.activate_key_modes();
        let generation = session.frame.input.keymap.which_key_generation();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                session.activate_key_modes();
            }
        });
        assert_eq!(allocations, 0, "unchanged modes");
        assert_eq!(
            session.frame.input.keymap.which_key_generation(),
            generation
        );

        // Switching between mode sets reuses the retained list.
        let keymap = &mut session.frame.input.keymap;
        let isearch = [KeyMode::Minibuffer, KeyMode::Isearch];
        keymap.set_modes(&crate::mode::ORG_MODE, &isearch, &[]);
        keymap.set_modes(&crate::mode::ORG_MODE, &[], &[]);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..50 {
                keymap.set_modes(&crate::mode::ORG_MODE, &isearch, &[]);
                keymap.set_modes(&crate::mode::ORG_MODE, &[], &[]);
            }
        });
        assert_eq!(allocations, 0, "alternating modes");
    }

    #[test]
    fn document_reflow_resets_the_visible_styling_hold() {
        let fixture = Fixture::new("reflow-resets-style-hold");
        let mut session = session(&fixture, 100);
        let now = Instant::now();
        session.navigation.app.record_resize(54, 10);
        assert!(session.navigation.app.reflow_pending());
        session.frame.display.styling_hold_since = Some(now - buffer::STYLE_HOLD_LIMIT);
        assert!(session.hold_visible_window_frame(now));
        assert_eq!(session.frame.display.styling_hold_since, None);

        // A peer's Buffer owns staged reflow/preview holds; its inner App
        // reports no StyledRows geometry even while the buffer must wait.
        let (mut session, peer) = wrapping_split(&fixture, 100);
        land_other_window(&mut session);
        let reference = window::WindowRef {
            frame: session.frame.selection.id(),
            window: peer,
        };
        let buffer = session.navigation.parked_view_mut(reference).unwrap();
        let navigation::Buffer::Document(document) = buffer else {
            panic!("document fixture")
        };
        document.app.record_resize(32, 10);
        let (_sender, receiver) = crate::worker::ui_channel(crate::wake::WORKER_RESULTS);
        document.stage_rx = Some(receiver.into());
        assert!(!buffer::StyledRows::geometry_pending(&document.app));
        assert!(buffer.geometry_pending());
        session.frame.display.styling_hold_since = Some(now - buffer::STYLE_HOLD_LIMIT);
        assert!(session.hold_visible_window_frame(now));
        assert_eq!(session.frame.display.styling_hold_since, None);
    }

    #[test]
    fn frame_owns_styling_clock_and_preserves_it_under_covering_overlay() {
        let fixture = Fixture::new("frame-styling-owner");
        let mut session = session(&fixture, 100);
        let now = Instant::now();
        let started = now - Duration::from_millis(20);
        session.frame.display.styling_hold_since = Some(started);

        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            assert!(!session.hold_visible_window_frame(now));
        });
        assert_eq!(allocations, 0, "ready visible-window hold check");
        assert_eq!(session.frame.display.styling_hold_since, None);

        session.frame.display.styling_hold_since = Some(started);
        session.frame.input.overlay =
            Overlay::FileInfo(file_info::FileInfo::open(fixture.path("a.org"), None));
        assert!(!session.hold_visible_window_frame(now));
        assert_eq!(
            session.frame.display.styling_hold_since,
            Some(started),
            "a covering overlay keeps the frame clock untouched"
        );
    }

    struct Fixture {
        root: PathBuf,
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            let root =
                std::env::temp_dir().join(format!("ov-windows-{name}-{}", std::process::id()));
            fs::create_dir_all(&root).unwrap();
            let root = root.canonicalize().unwrap();
            for (file, heading) in [("a.org", "Alpha"), ("b.org", "Beta")] {
                let mut text = format!("* {heading}\n");
                for line in 0..80 {
                    text.push_str(&format!(
                        "* {heading} {line}\n{heading} paragraph {line}\n\n"
                    ));
                }
                fs::write(root.join(file), text).unwrap();
            }
            Self { root }
        }

        fn path(&self, file: &str) -> PathBuf {
            self.root.join(file)
        }

        fn document(&self, file: &str, width: usize) -> navigation::DocumentBuffer {
            let path = self.path(file);
            let raw = fs::read_to_string(&path).unwrap();
            let document = OutlineDocument::from_source(&crate::mode::ORG_MODE, &raw, &path);
            let app = App::from_document(&document, &path, width, 30);
            navigation::DocumentBuffer::new(app, document)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn admit_frame_previews(session: &mut SessionRuntime) -> bool {
        session.frame.optional_dirty |= PREVIEW_READY_DIRTY;
        super::super::update_optional_work(session, PREVIEW_READY_DIRTY)
    }

    #[test]
    fn publication_bits_arm_only_their_existing_collectors() {
        let adopted = MODE_UPDATE_DIRTY
            | FILE_SUBSCRIPTION_DIRTY
            | FILE_RESULTS_DIRTY
            | BACKGROUND_NOTICES_DIRTY
            | DISK_FAILURE_DIRTY
            | DISK_CONTEXT_DIRTY;
        for &(bit, _) in wake::WORKER_BIT_NAMES {
            assert_eq!(
                u64::from(adopted) & bit,
                0,
                "admission names must not alias"
            );
        }
        assert_eq!(publication_work(0, false), 0);
        assert_eq!(publication_work(wake::SOURCE_RESULTS, true), 0);
        assert_eq!(
            publication_work(wake::FILE_RESULTS, true),
            FILE_RESULTS_DIRTY
        );
        assert_eq!(
            publication_work(wake::MODE_RESULTS, true),
            MODE_UPDATE_DIRTY
        );
        assert_eq!(
            publication_work(wake::WORKER_RESULTS, true),
            MODE_UPDATE_DIRTY
        );
        assert_eq!(
            publication_work(wake::CONTROLLER_RESULTS, true),
            MODE_UPDATE_DIRTY
        );
        assert_eq!(publication_work(0, true), FALLBACK_RESULTS_DIRTY);
        assert_eq!(
            publication_work(wake::TERMINAL_CAUSE, true),
            FALLBACK_RESULTS_DIRTY
        );
    }

    #[test]
    fn disk_context_and_notice_collectors_follow_mutations_without_warm_allocations() {
        let fixture = Fixture::new("disk-context-triggers");
        let mut session = session(&fixture, 100);
        let state = fixture.root.join("state");
        session
            .messages
            .enable_disk_log(disk_log::DiskLog::start(state.clone()));
        super::super::poll_loop_log_and_notices(&mut session);
        assert_eq!(session.messages.disk_context_updates, 1);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                super::super::poll_loop_log_and_notices(&mut session);
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!(session.messages.disk_context_updates, 1);
        assert_eq!(session.messages.disk_failure_collections, 0);
        assert_eq!(session.messages.background_notice_collections, 0);

        session.navigation.switch_buffer(
            (fixture.path("b.org"), None),
            navigation::Buffer::Document(Box::new(fixture.document("b.org", 100))),
            navigation::Leave::FORWARD,
        );
        super::super::poll_loop_log_and_notices(&mut session);
        assert_eq!(session.messages.disk_context_updates, 2);
        session.lay_out_windows(ScreenSize {
            width: 54,
            height: 30,
        });
        super::super::poll_loop_log_and_notices(&mut session);
        assert_eq!(session.messages.disk_context_updates, 3);
        session.frame.optional_dirty |= DISK_FAILURE_DIRTY;
        super::super::poll_loop_log_and_notices(&mut session);
        super::super::poll_loop_log_and_notices(&mut session);
        assert_eq!(session.messages.disk_failure_collections, 1);
        session.messages.push_error("Context marker".into());
        drop(session);
        let output = fs::read_to_string(state.join("org-view.jsonl")).unwrap();
        let record: serde_json::Value = serde_json::from_str(output.trim()).unwrap();
        assert_eq!(record["file"], fixture.path("b.org").to_str().unwrap());
        assert_eq!(record["terminal"]["width"], 54);
        assert_eq!(record["terminal"]["height"], 30);
        assert_eq!(record["mode"], "core/org-mode");
    }

    #[test]
    fn file_collectors_stay_dormant_between_resource_and_result_triggers() {
        let fixture = Fixture::new("file-collector-triggers");
        let mut session = session(&fixture, 100);
        super::super::poll_loop_file_monitor(&mut session);
        assert_eq!(session.file_monitor.reconciliations, 1);
        assert_eq!(session.file_monitor.collections, 0);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                super::super::poll_loop_file_monitor(&mut session);
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!(session.file_monitor.reconciliations, 1);
        assert_eq!(session.file_monitor.collections, 0);

        session.navigation.switch_buffer(
            (fixture.path("b.org"), None),
            navigation::Buffer::Document(Box::new(fixture.document("b.org", 100))),
            navigation::Leave::FORWARD,
        );
        super::super::poll_loop_file_monitor(&mut session);
        assert_eq!(session.file_monitor.reconciliations, 2);
        assert_eq!(session.file_monitor.collections, 0);
        session.frame.optional_dirty |= FILE_RESULTS_DIRTY;
        super::super::poll_loop_file_monitor(&mut session);
        assert_eq!(session.file_monitor.collections, 1);
        super::super::poll_loop_file_monitor(&mut session);
        assert_eq!(session.file_monitor.collections, 1);
    }

    #[test]
    fn file_subscription_tracks_painted_window_membership_without_warm_allocations() {
        let fixture = Fixture::new("file-window-membership");
        let mut session = session(&fixture, 100);
        assert!(session.split_window_right());
        let layout = session.navigation.window().frame_layout();
        session
            .frame
            .plan_other_windows(&session.navigation, layout);
        assert_ne!(session.frame.optional_dirty & FILE_SUBSCRIPTION_DIRTY, 0);
        assert!(session.frame.early_work_pending());
        session.frame.optional_dirty = 0;
        assert!(!session.frame.early_work_pending());
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                session
                    .frame
                    .plan_other_windows(&session.navigation, layout);
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!(session.frame.optional_dirty, 0);
        session.frame.hide_other_windows();
        assert_ne!(session.frame.optional_dirty & FILE_SUBSCRIPTION_DIRTY, 0);
        session.frame.optional_dirty = 0;
        session.frame.hide_other_windows();
        assert_eq!(session.frame.optional_dirty, 0);
        session
            .frame
            .plan_other_windows(&session.navigation, layout);
        assert_ne!(session.frame.optional_dirty & FILE_SUBSCRIPTION_DIRTY, 0);
    }

    #[test]
    fn unrelated_key_leaves_optional_work_dormant() {
        let fixture = Fixture::new("unrelated-optional-work");
        let mut session = session(&fixture, 100);
        dispatch_and_drain(
            &mut session,
            ViewCommand::ForwardChar,
            KeyEvent::new(KeyCode::Right, KeyModifiers::NONE),
        );
        assert_eq!(session.frame.optional_dirty, 0);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                super::super::update_optional_work(&mut session, u32::MAX);
            }
        });
        assert_eq!(session.frame.optional_dirty, 0);
        assert_eq!(session.frame.optional_deadline, None);
        assert_eq!(allocations, 0);
    }

    #[test]
    fn optional_admission_keeps_later_bits_and_the_source_deadline() {
        let fixture = Fixture::new("optional-admission-order");
        let mut session = session(&fixture, 100);
        let deadline = Instant::now() + Duration::from_secs(1);
        session.frame.optional_deadline = Some(deadline);
        session.frame.optional_dirty = PREVIEW_READY_DIRTY | CODE_HIGHLIGHT_DIRTY;
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            assert!(!super::super::update_optional_work(
                &mut session,
                SOURCE_DEMAND_DIRTY | SOURCE_RESULTS_DIRTY,
            ));
            assert_eq!(
                session.frame.optional_dirty,
                PREVIEW_READY_DIRTY | CODE_HIGHLIGHT_DIRTY
            );
            assert!(!super::super::update_optional_work(
                &mut session,
                PREVIEW_READY_DIRTY,
            ));
            assert_eq!(session.frame.optional_dirty, CODE_HIGHLIGHT_DIRTY);
            assert!(!super::super::update_optional_work(
                &mut session,
                CODE_HIGHLIGHT_DIRTY,
            ));
        });
        assert_eq!(session.frame.optional_dirty, 0);
        assert_eq!(session.frame.optional_deadline, Some(deadline));
        assert_eq!(allocations, 0);
    }

    #[test]
    fn unrelated_source_key_keeps_both_source_bits_clear() {
        let fixture = Fixture::new("unrelated-source-optional-work");
        for width in [100, 54] {
            let mut session = rust_session(&fixture, width);
            session
                .navigation
                .source_view
                .as_mut()
                .unwrap()
                .wait_for_frame_fixture();
            present_cursor_frame(&mut session, width);
            for _ in 0..3 {
                session.frame.optional_dirty |= session
                    .navigation
                    .source_view
                    .as_ref()
                    .unwrap()
                    .optional_work();
                super::super::update_optional_work(&mut session, u32::MAX);
            }
            let readiness = session
                .navigation
                .source_view
                .as_ref()
                .unwrap()
                .source_result_readiness();
            assert_eq!(session.frame.optional_dirty, 0);
            dispatch_and_drain(
                &mut session,
                ViewCommand::ForwardChar,
                KeyEvent::new(KeyCode::Right, KeyModifiers::NONE),
            );
            let view = session.navigation.source_view.as_ref().unwrap();
            assert_eq!(view.optional_work(), 0);
            assert_eq!(view.source_result_readiness(), readiness);
            assert_eq!(session.frame.optional_dirty, 0);
            assert_eq!(session.frame.optional_deadline, None);
        }
    }

    fn session(fixture: &Fixture, width: usize) -> SessionRuntime {
        session_on(fixture, "a.org", width, TEST_MINIMUM)
    }

    fn entry_session(fixture: &Fixture, width: usize) -> SessionRuntime {
        let mut runtime = session(fixture, width);
        let opening = entry_view::Opening::start(
            &runtime.navigation,
            &crate::mode::DIRECTORY_MODE,
            fixture.root.clone(),
            runtime.frame.display.requested,
        )
        .unwrap();
        let due = Instant::now() + Duration::from_secs(10);
        while opening.poll(&mut runtime.navigation).is_none() {
            assert!(Instant::now() < due);
            std::thread::sleep(Duration::from_millis(1));
        }
        settle_entry_frame(&mut runtime);
        runtime
    }

    fn settle_entry_frame(runtime: &mut SessionRuntime) {
        let due = Instant::now() + Duration::from_secs(10);
        let mut opening = None;
        loop {
            runtime.frame.optional_dirty |= PREVIEW_READY_DIRTY;
            super::super::poll_entry_early(runtime, &mut opening);
            super::super::poll_entry_after_pacing(runtime);
            if runtime.frame.optional_dirty & PREVIEW_READY_DIRTY == 0 {
                break;
            }
            assert!(Instant::now() < due, "entry frame did not settle");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn entry_unrelated_turns_skip_both_admissions_and_allocate_nothing() {
        let fixture = Fixture::new("entry-dormant-frame");
        for width in [100, 54] {
            let mut runtime = entry_session(&fixture, width);
            let mut opening = None;
            runtime.frame.display.redraw = false;
            runtime.frame.optional_dirty |= PREVIEW_READY_DIRTY;
            super::super::poll_entry_early(&mut runtime, &mut opening);
            assert_eq!(runtime.frame.optional_dirty & PREVIEW_READY_DIRTY, 0);
            assert!(!runtime.frame.display.redraw);
            let before = runtime
                .navigation
                .app
                .entries
                .as_ref()
                .unwrap()
                .admissions_for_test();
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..100 {
                    assert!(matches!(
                        super::super::poll_entry_early(&mut runtime, &mut opening),
                        super::super::EntryPoll::Keep
                    ));
                    assert!(!super::super::poll_entry_after_pacing(&mut runtime));
                }
            });
            assert_eq!(allocations, 0);
            assert_eq!(
                runtime
                    .navigation
                    .app
                    .entries
                    .as_ref()
                    .unwrap()
                    .admissions_for_test(),
                before
            );
        }
    }

    #[test]
    fn entry_metadata_released_during_pacing_publishes_without_another_turn() {
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        };
        let fixture = Fixture::new("entry-paced-metadata");
        for width in [100, 54] {
            for input_during_pacing in [false, true] {
                let mut runtime = entry_session(&fixture, width);
                let released = Arc::new(AtomicBool::new(false));
                let gate = released.clone();
                let job = crate::worker::WorkerJob::spawn("test-paced-metadata", move |permit| {
                    while !gate.load(Ordering::Acquire) {
                        permit.check()?;
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    Ok(super::super::file_info::SelectionInfo {
                        details: "PACED METADATA".into(),
                    })
                });
                runtime
                    .navigation
                    .app
                    .entries
                    .as_mut()
                    .unwrap()
                    .set_metadata_for_test(job);
                runtime.frame.optional_dirty |= PREVIEW_READY_DIRTY;
                let mut opening = None;
                super::super::poll_entry_early(&mut runtime, &mut opening);
                assert!(
                    !runtime.navigation.app.entries.as_ref().unwrap().waiting(),
                    "metadata is delivery work, not a host interaction barrier"
                );
                assert_ne!(runtime.frame.optional_dirty & PREVIEW_READY_DIRTY, 0);
                if input_during_pacing {
                    // Input returns before paced collection; retain its bit.
                    super::super::poll_entry_early(&mut runtime, &mut opening);
                    assert_ne!(runtime.frame.optional_dirty & PREVIEW_READY_DIRTY, 0);
                }
                released.store(true, Ordering::Release);
                runtime
                    .navigation
                    .app
                    .entries
                    .as_mut()
                    .unwrap()
                    .wait_metadata_for_test();
                // Neither new input nor C894 collection supplies this admission.
                assert!(super::super::poll_entry_after_pacing(&mut runtime));
                assert!(runtime
                    .navigation
                    .app
                    .entries
                    .as_ref()
                    .unwrap()
                    .modeline_details()
                    .contains("PACED METADATA"));
                assert_eq!(runtime.frame.optional_dirty & PREVIEW_READY_DIRTY, 0);
                let before = runtime
                    .navigation
                    .app
                    .entries
                    .as_ref()
                    .unwrap()
                    .admissions_for_test();
                assert!(!super::super::poll_entry_after_pacing(&mut runtime));
                assert_eq!(
                    runtime
                        .navigation
                        .app
                        .entries
                        .as_ref()
                        .unwrap()
                        .admissions_for_test(),
                    before
                );
            }
        }
    }

    #[test]
    fn clean_entry_resize_arms_geometry_without_a_worker_wake() {
        let fixture = Fixture::new("entry-clean-resize");
        let mut runtime = entry_session(&fixture, 100);
        let before = runtime
            .navigation
            .app
            .entries
            .as_ref()
            .unwrap()
            .admissions_for_test()
            .1;
        runtime.lay_out_windows(ScreenSize {
            width: 54,
            height: 30,
        });
        refit(&mut runtime);
        assert_ne!(runtime.frame.optional_dirty & PREVIEW_READY_DIRTY, 0);
        let mut opening = None;
        super::super::poll_entry_early(&mut runtime, &mut opening);
        let entries = runtime.navigation.app.entries.as_ref().unwrap();
        assert_eq!(entries.admissions_for_test().1, before + 1);
        assert!(
            entries
                .allocations(runtime.navigation.app.frame_layout())
                .entries
                .width
                <= 54
        );
        super::super::poll_entry_after_pacing(&mut runtime);
        assert_eq!(
            runtime
                .navigation
                .app
                .entries
                .as_ref()
                .unwrap()
                .admissions_for_test()
                .1,
            before + 1
        );
        settle_entry_frame(&mut runtime);
    }

    #[test]
    fn parked_entry_guard_skips_clean_layout_and_delivers_resize_once() {
        let fixture = Fixture::new("parked-entry-admission");
        for width in [100, 54] {
            let mut runtime = entry_session(&fixture, width);
            let owner = runtime.navigation.selected_window_ref();
            assert!(runtime.split_window(window::Axis::Rows));
            let other = runtime
                .frame
                .selection
                .windows()
                .next(owner.window)
                .unwrap();
            assert!(runtime.select_window(other));
            show(&mut runtime, &fixture, "a.org");
            refit(&mut runtime);
            settle_entry_frame(&mut runtime);
            let interval = runtime.frame.display.frame_rate.interval();
            runtime.frame.display.redraw = false;
            runtime.frame.optional_dirty |= PREVIEW_READY_DIRTY;
            super::super::poll_entry_early(&mut runtime, &mut None);
            assert_eq!(runtime.frame.optional_dirty & PREVIEW_READY_DIRTY, 0);
            assert!(!runtime.frame.display.redraw);
            let peer = runtime.navigation.attached_window_mut(owner).unwrap();
            let before = peer.view.entry_window().unwrap().admissions_for_test();
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..100 {
                    assert!(!peer.view.poll_background(interval));
                }
            });
            assert_eq!(allocations, 0);
            assert_eq!(
                peer.view.entry_window().unwrap().admissions_for_test(),
                before
            );
            runtime.lay_out_windows(ScreenSize { width, height: 36 });
            let peer = runtime.navigation.attached_window_mut(owner).unwrap();
            assert!(peer.view.entry_window().unwrap().pending());
            let before = peer.view.entry_window().unwrap().admissions_for_test();
            peer.view.poll_background(interval);
            let after = peer.view.entry_window().unwrap().admissions_for_test();
            assert_eq!(after.3, before.3 + 1);
            assert_eq!(after.1, before.1 + 1);
            settle_entry_frame(&mut runtime);
            let peer = runtime.navigation.attached_window_mut(owner).unwrap();
            let before = peer.view.entry_window().unwrap().admissions_for_test();
            peer.view.entry_window().unwrap().dirty |= entry_view::ENTRY_PREVIEW;
            runtime.frame.optional_dirty |= PREVIEW_READY_DIRTY;
            super::super::poll_entry_after_pacing(&mut runtime);
            let peer = runtime.navigation.attached_window_mut(owner).unwrap();
            assert_eq!(
                peer.view.entry_window().unwrap().admissions_for_test().3,
                before.3 + 1
            );
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..100 {
                    peer.view.poll_background(interval);
                }
            });
            assert_eq!(allocations, 0);
            // The new triggered parked-entry pass also stays allocation-free.
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..100 {
                    runtime.frame.optional_dirty |= PREVIEW_READY_DIRTY;
                    super::super::poll_entry_after_pacing(&mut runtime);
                }
            });
            assert_eq!(allocations, 0);
        }
    }

    #[test]
    fn shared_entry_refresh_reaches_a_settled_peer_and_keeps_its_query() {
        let fixture = Fixture::new("entry-shared-frame-delivery");
        for width in [100, 54] {
            let mut runtime = entry_session(&fixture, width);
            let primary = runtime.navigation.selected_window_ref();
            assert!(runtime.split_window(window::Axis::Rows));
            let window = runtime
                .frame
                .selection
                .windows()
                .next(primary.window)
                .unwrap();
            let peer = window::WindowRef {
                frame: primary.frame,
                window,
            };
            runtime
                .navigation
                .app
                .entries
                .as_mut()
                .unwrap()
                .command_text(ViewCommand::InputSelfInsert, "b.org");
            runtime
                .navigation
                .parked_entry_window(peer)
                .unwrap()
                .2
                .command_text(ViewCommand::InputSelfInsert, "a.org");
            settle_entry_frame(&mut runtime);
            let before = runtime
                .navigation
                .parked_entry_window(peer)
                .unwrap()
                .2
                .pointer_generation();
            runtime
                .navigation
                .app
                .entries
                .as_mut()
                .unwrap()
                .named_command(ViewCommand::EntryRefresh);
            // The UI mutation arms the frame. No peer input is admitted.
            runtime.frame.optional_dirty |= PREVIEW_READY_DIRTY;
            settle_entry_frame(&mut runtime);
            let selected = runtime.navigation.app.entries.as_ref().unwrap();
            assert_eq!(selected.minibuffer_prompt().unwrap().query, "b.org");
            assert_eq!(selected.selected_target().unwrap().0, fixture.path("b.org"));
            let parked = runtime.navigation.parked_entry_window(peer).unwrap().2;
            assert!(parked.pointer_generation() > before);
            assert_eq!(parked.minibuffer_prompt().unwrap().query, "a.org");
            assert_eq!(parked.selected_target().unwrap().0, fixture.path("a.org"));
        }
    }

    #[test]
    #[ignore = "manual pinned entry idle-pass instruction measurement"]
    fn entry_idle_pass_profile() {
        use std::hint::black_box;
        let fixture = Fixture::new("entry-idle-profile");
        for width in [100, 54] {
            let mut session = session(&fixture, width);
            let opening = entry_view::Opening::start(
                &session.navigation,
                &crate::mode::DIRECTORY_MODE,
                fixture.root.clone(),
                session.frame.display.requested,
            )
            .unwrap();
            let deadline = Instant::now() + Duration::from_secs(10);
            while opening.poll(&mut session.navigation).is_none() {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(1));
            }
            // Warm all jobs, including metadata which is not part of waiting().
            for _ in 0..100 {
                admit_frame_previews(&mut session);
                std::thread::sleep(Duration::from_millis(1));
            }
            let mut pending_entries = None;
            let mut pass = || {
                black_box(super::super::poll_entry_early(
                    &mut session,
                    &mut pending_entries,
                ));
                black_box(super::super::poll_entry_after_pacing(&mut session));
            };
            for _ in 0..100 {
                pass();
            }
            for sample in 0..3 {
                let (_, small) = crate::directory::profile_harness::sample(|| {
                    for _ in 0..10_000 {
                        pass();
                    }
                });
                let (_, large) = crate::directory::profile_harness::sample(|| {
                    for _ in 0..20_000 {
                        pass();
                    }
                });
                println!(
                    "entry_idle_pass width={width} sample={sample} instructions_per_pass={} allocations_per_pass={}",
                    (large.instructions.unwrap() - small.instructions.unwrap()) as f64 / 10_000.0,
                    large.allocations.saturating_sub(small.allocations) as f64 / 10_000.0,
                );
            }
        }
    }

    #[test]
    fn held_search_command_waits_without_deferred_spin_and_keeps_ingress_authority() {
        let fixture = Fixture::new("held-search-command");
        let mut session = session(&fixture, 100);
        let owner = SearchCommandOwner {
            runtime: session
                .navigation
                .displayed_identity
                .as_ref()
                .unwrap()
                .runtime()
                .unwrap(),
            window: session.navigation.selected_window_ref(),
            generation: 7,
        };
        let input = &mut session.frame.input;
        let mut event = InputEvent::observed(
            Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            interaction_statistics::Kind::Key,
            Instant::now(),
        );
        let id = event.stamp.as_ref().unwrap().id;
        input.admit_input(&mut event);
        let event = input.interaction_timing.enter(event, Instant::now());
        input.hold_search_command(owner, ViewCommand::MenuAccept, event, false);
        assert!(!input.has_deferred_input());
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                assert!(!input.release_search_command(Some(owner), false));
            }
        });
        assert_eq!(allocations, 0);
        let edit = Event::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        let next = input
            .poll_input(
                Duration::ZERO,
                |_| Ok(true),
                || Ok(InputEvent::synthetic(edit.clone())),
            )
            .unwrap()
            .unwrap();
        assert!(!next.1);
        assert_eq!(
            next.0.event, edit,
            "typing reaches the normal dispatcher while held"
        );
        assert!(input.release_search_command(Some(owner), true));
        let mut resumed = input.deferred_event.take().unwrap();
        assert_eq!(resumed.stamp.as_ref().unwrap().id, id);
        assert!(resumed.take_cursor_publication().is_some());
        assert!(resumed.take_cursor_publication().is_none());
        assert_eq!(input.take_unkeyed_command(), Some(ViewCommand::MenuAccept));
        assert!(input.pending_search_command.is_none());
    }

    #[test]
    fn held_search_command_is_cancelled_when_edit_cancel_or_owner_changes() {
        let fixture = Fixture::new("held-search-invalidation");
        let mut session = session(&fixture, 100);
        let owner = SearchCommandOwner {
            runtime: session
                .navigation
                .displayed_identity
                .as_ref()
                .unwrap()
                .runtime()
                .unwrap(),
            window: session.navigation.selected_window_ref(),
            generation: 7,
        };
        for replacement in [
            None,
            Some(SearchCommandOwner {
                generation: 8,
                ..owner
            }),
            Some(SearchCommandOwner {
                window: window::WindowRef {
                    frame: owner.window.frame,
                    window: WindowId::at(3),
                },
                ..owner
            }),
        ] {
            session.frame.input.hold_search_command(
                owner,
                ViewCommand::MenuAccept,
                Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
                false,
            );
            assert!(!session
                .frame
                .input
                .release_search_command(replacement, true));
            assert!(session.frame.input.pending_search_command.is_none());
            assert!(!session.frame.input.has_deferred_input());
        }
    }

    #[test]
    fn held_named_search_command_restores_cause_without_becoming_a_key_command() {
        let fixture = Fixture::new("held-named-search");
        let mut session = session(&fixture, 100);
        let owner = SearchCommandOwner {
            runtime: session
                .navigation
                .displayed_identity
                .as_ref()
                .unwrap()
                .runtime()
                .unwrap(),
            window: session.navigation.selected_window_ref(),
            generation: 1,
        };
        let input = &mut session.frame.input;
        let mut event = InputEvent::observed(
            Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            interaction_statistics::Kind::Key,
            Instant::now(),
        );
        let id = event.stamp.as_ref().unwrap().id;
        input.admit_input(&mut event);
        let event = input.interaction_timing.enter(event, Instant::now());
        input.hold_search_command(owner, ViewCommand::MenuAccept, event, true);
        assert!(input.release_search_command(Some(owner), true));
        assert!(input.deferred_event.is_none());
        assert!(matches!(
            input.take_input(None, None),
            super::super::input_orchestration::InputChoice::Named(ViewCommand::MenuAccept)
        ));
        assert_eq!(
            input
                .interaction_timing
                .current_context()
                .unwrap()
                .event_id
                .0,
            id
        );
        assert!(input.current_cursor_publication.is_some());
        assert!(input.pending_search_command.is_none());
    }

    #[test]
    fn held_search_steps_preserve_order_across_each_selection_work_generation() {
        let fixture = Fixture::new("held-search-step-order");
        for commands in [
            vec![ViewCommand::IsearchForward; 3],
            vec![
                ViewCommand::IsearchForward,
                ViewCommand::IsearchReverse,
                ViewCommand::IsearchForward,
                ViewCommand::IsearchReverse,
            ],
        ] {
            let mut session = session(&fixture, 100);
            let mut owner = SearchCommandOwner {
                runtime: session
                    .navigation
                    .displayed_identity
                    .as_ref()
                    .unwrap()
                    .runtime()
                    .unwrap(),
                window: session.navigation.selected_window_ref(),
                generation: 1,
            };
            let input = &mut session.frame.input;
            let mut ids = Vec::new();
            for command in &commands {
                let mut event = InputEvent::observed(
                    Event::Key(KeyEvent::new(KeyCode::Null, KeyModifiers::NONE)),
                    interaction_statistics::Kind::Key,
                    Instant::now(),
                );
                ids.push(event.stamp.as_ref().unwrap().id);
                input.admit_input(&mut event);
                let event = input.interaction_timing.enter(event, Instant::now());
                input.hold_search_command(owner, *command, event, false);
            }
            assert_eq!(input.pending_search_commands.len(), commands.len() - 1);
            let mut actual = search_ui::SearchSession::default();
            actual.occurrences.occurrences = (0..10)
                .map(|row| search_ui::SearchOccurrence {
                    row,
                    start: 0,
                    end: 1,
                    paint_start: 0,
                    paint_end: 0,
                })
                .collect();
            let mut expected = actual.clone();
            for (index, command) in commands.iter().enumerate() {
                assert!(!input.release_search_command(Some(owner), false));
                assert!(input.release_search_command(Some(owner), true));
                let mut event = input.deferred_event.take().unwrap();
                assert_eq!(event.stamp.as_ref().unwrap().id, ids[index]);
                input.admit_input(&mut event);
                input.interaction_timing.enter(event, Instant::now());
                assert!(
                    matches!(input.resolve_key(KeyEvent::new(KeyCode::Null, KeyModifiers::NONE), true),
                    KeyResolution::Command(resolved) if resolved == *command)
                );
                let direction = if *command == ViewCommand::IsearchForward {
                    1
                } else {
                    -1
                };
                actual.search_direction(direction);
                expected.search_direction(direction);
                owner.generation += 1;
                input.finish_search_command(Some(owner));
            }
            assert_eq!(actual.occurrences, expected.occurrences);
            if commands
                .iter()
                .all(|command| *command == ViewCommand::IsearchForward)
            {
                assert_eq!(actual.occurrences.selected, 3);
            }
            assert!(input.pending_search_command.is_none());
            assert!(input.pending_search_commands.is_empty());
        }
    }

    #[test]
    fn held_search_queue_is_bounded_and_real_query_edits_cancel_every_intent() {
        let fixture = Fixture::new("held-search-bounded");
        let mut session = session(&fixture, 100);
        let owner = SearchCommandOwner {
            runtime: session
                .navigation
                .displayed_identity
                .as_ref()
                .unwrap()
                .runtime()
                .unwrap(),
            window: session.navigation.selected_window_ref(),
            generation: 1,
        };
        let input = &mut session.frame.input;
        let capacity = input.pending_search_commands.capacity();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..MAX_TYPEAHEAD + 2 {
                input.hold_search_command(
                    owner,
                    ViewCommand::IsearchForward,
                    Event::Key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)),
                    false,
                );
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!(input.pending_search_commands.capacity(), capacity);
        assert_eq!(input.pending_search_commands.len(), MAX_TYPEAHEAD - 1);
        assert!(!input.release_search_command(
            Some(SearchCommandOwner {
                generation: 2,
                ..owner
            }),
            true
        ));
        assert!(input.pending_search_command.is_none());
        assert!(input.pending_search_commands.is_empty());
        assert!(!input.has_deferred_input());
    }

    #[test]
    fn pending_search_gate_uses_shared_action_interpretation() {
        let key = KeyEvent::new(KeyCode::Null, KeyModifiers::NONE);
        for command in [
            ViewCommand::MenuAccept,
            ViewCommand::IsearchForward,
            ViewCommand::IsearchReverse,
            ViewCommand::MenuNext,
            ViewCommand::MenuPrevious,
            ViewCommand::SelectionStart,
            ViewCommand::SelectionEnd,
            ViewCommand::PageDown,
            ViewCommand::HalfPageUp,
            ViewCommand::Recenter,
            ViewCommand::IsearchCompleteWord,
        ] {
            assert!(super::super::search_command_needs_results(
                Some(command),
                Some(key)
            ));
        }
        for command in [
            ViewCommand::MenuCancel,
            ViewCommand::InputDeleteBackward,
            ViewCommand::InputBackwardChar,
            ViewCommand::InputKillAll,
        ] {
            assert!(!super::super::search_command_needs_results(
                Some(command),
                Some(key)
            ));
        }
        assert!(!super::super::search_command_needs_results(
            None,
            Some(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE))
        ));
    }

    #[test]
    fn other_link_reuses_generated_origin_and_preserves_its_window() {
        let fixture = Fixture::new("other-generated-link");
        let mut session = session(&fixture, 101);
        let path = fixture.path("*generated*");
        let prepared = OutlineDocument::from_source(
            &crate::mode::LOG_MODE,
            "* First\nbody\n* Second\ntail\n",
            &path,
        );
        let app = App::from_document(&prepared, &path, 101, 30);
        assert!(session.navigation.switch_buffer(
            (path.clone(), None),
            navigation::Buffer::Document(Box::new(navigation::DocumentBuffer::new(
                app,
                prepared.clone(),
            ))),
            navigation::Leave::BACK,
        ));
        let origin = session.frame.selection.selected();
        let before = session.navigation.app.current_mark();
        let history = session.navigation.file_history.clone();
        assert!(session.split_window_right());
        let other = session.frame.selection.windows().next(origin).unwrap();
        assert!(session.select_window(other));
        show(&mut session, &fixture, "b.org");
        assert!(session.select_window(origin));
        // Returning to the narrower origin can stage a reflow. Interactive
        // input waits for it before the next window command is dispatched.
        land_stage(&mut session);

        let opened = crate::tui::activate_document_link_other(
            &mut session,
            &prepared,
            crate::tui::LinkActivation {
                link: "line:3".to_owned(),
                prepared_offset: Some(0),
                external: false,
                pointer: None,
            },
        );
        assert!(opened.is_none(), "the shared interpretation lands locally");
        assert_eq!(session.frame.selection.selected(), other);
        assert_eq!(session.navigation.current_path, path);
        assert!(session
            .navigation
            .app
            .buffer
            .prepared_document()
            .shares_prepared(&prepared));
        assert_eq!(
            session.navigation.app.buffer.major_mode().name,
            crate::mode::LOG_MODE.name
        );
        assert_eq!(
            session
                .navigation
                .app
                .editor_origin()
                .unwrap()
                .line_column()
                .0,
            3
        );
        assert!(session.select_window(origin));
        assert_eq!(session.navigation.app.current_mark(), before);
        assert_eq!(session.navigation.file_history, history);
    }

    #[test]
    fn other_link_refuses_narrow_split_without_changing_origin() {
        let fixture = Fixture::new("other-link-narrow");
        let mut session = session(&fixture, 79);
        let origin = session.frame.selection.selected();
        let before = session.navigation.app.current_mark();
        let prepared = session.navigation.app.buffer.prepared_document().clone();
        assert!(crate::tui::activate_document_link_other(
            &mut session,
            &prepared,
            crate::tui::LinkActivation {
                link: "line:3".to_owned(),
                prepared_offset: Some(0),
                external: false,
                pointer: None,
            },
        )
        .is_none());
        assert_eq!(session.frame.selection.windows().len(), 1);
        assert_eq!(session.frame.selection.selected(), origin);
        assert_eq!(session.navigation.app.current_mark(), before);
        assert_eq!(echo(&session), "Window too narrow to split");
    }

    #[test]
    fn source_unsupported_scheme_and_web_link_keep_the_origin_window() {
        let fixture = Fixture::new("other-source-external");
        let mut session = rust_session(&fixture, 120);
        let origin_window = session.frame.selection.selected();
        let origin_path = session.navigation.current_path.clone();
        for link in ["mailto:user@example.com", "https://example.com/"] {
            let job = crate::tui::activate_source_link_other(&mut session, &origin_path, link);
            drop(job);
            assert_eq!(session.frame.selection.windows().len(), 1, "{link}");
            assert_eq!(session.frame.selection.selected(), origin_window, "{link}");
        }
    }

    #[test]
    fn other_link_peer_reuse_requires_exact_prepared_origin() {
        let fixture = Fixture::new("other-link-same-key");
        let mut session = session(&fixture, 101);
        let path = fixture.path("a.org");
        let origin_document = session.navigation.app.buffer.prepared_document().clone();
        let origin = session.frame.selection.selected();
        assert!(session.split_window_right());
        let other = session.frame.selection.windows().next(origin).unwrap();
        assert!(session.select_window(other));
        let different = OutlineDocument::from_source(
            &crate::mode::ORG_MODE,
            "* Different preparation\n",
            &path,
        );
        let app = App::from_document(&different, &path, 50, 30);
        assert!(session.navigation.switch_buffer(
            (path.clone(), None),
            navigation::Buffer::Document(Box::new(navigation::DocumentBuffer::new(
                app,
                different.clone(),
            ))),
            navigation::Leave::BACK,
        ));
        assert!(session
            .navigation
            .reuse_parked_document(session.reference(origin), &(path.clone(), None), &different,)
            .is_none());
        let borrowed = session
            .navigation
            .reuse_parked_document(session.reference(origin), &(path, None), &origin_document)
            .expect("origin peer remains an exact reusable interpretation");
        let navigation::Buffer::Document(document) = borrowed.payload() else {
            panic!("origin was a document");
        };
        assert!(document
            .app
            .buffer
            .prepared_document()
            .shares_prepared(&origin_document));
    }

    #[test]
    fn zoxide_cancel_and_jump_keep_standalone_window_policy_and_collection() {
        let fixture = Fixture::new("zoxide-standalone");
        let destination = fixture.path("chosen");
        fs::create_dir(&destination).unwrap();
        fs::write(destination.join("chosen.org"), "* Chosen\n").unwrap();
        let mut runtime = session(&fixture, 100);
        let size = runtime.frame.display.requested;
        let policy = |root: PathBuf| root_policy::RootPolicy {
            invocation_directory: root,
            project_root: None,
        };
        let settle = |runtime: &mut SessionRuntime, opening: entry_view::Opening| {
            let due = Instant::now() + Duration::from_secs(10);
            while opening.poll(&mut runtime.navigation).is_none() {
                assert!(Instant::now() < due);
                std::thread::sleep(Duration::from_millis(1));
            }
            pick_invocation::configure(&mut runtime.navigation);
            loop {
                let entries = runtime.navigation.app.entries.as_mut().unwrap();
                entries.poll();
                entries.poll_selection(runtime.navigation.primary.selection_session.as_mut());
                if entries.pick_ready() {
                    break;
                }
                assert!(Instant::now() < due);
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        let opening = entry_view::Opening::jump(
            &runtime.navigation,
            fixture.root.clone(),
            policy(fixture.root.clone()),
            size,
        )
        .unwrap();
        runtime.navigation.primary.pick_invocation =
            Some(pick_invocation::Invocation::new(crate::pick::Options {
                single: false,
                format: crate::pick::Format::Paths0,
                types: crate::pick::Types::FILE,
                invocation_cwd: fixture.root.clone(),
                initial_query: "a.org".to_owned(),
                resume: None,
            }));
        settle(&mut runtime, opening);
        let owner = runtime.navigation.selected_window_ref();
        let candidate = runtime
            .navigation
            .app
            .entries
            .as_ref()
            .unwrap()
            .focused_candidate()
            .unwrap();
        let collection = runtime
            .navigation
            .primary
            .selection_session
            .as_mut()
            .unwrap();
        collection.collect(candidate.clone()).unwrap();
        let collection_id = collection.id();
        let checkpoint = runtime
            .navigation
            .app
            .entries
            .as_ref()
            .unwrap()
            .pick_query_focus();
        let menu = |runtime: &SessionRuntime| {
            Box::new(zoxide::Menu::new(
                runtime
                    .navigation
                    .app
                    .entries
                    .as_ref()
                    .unwrap()
                    .root()
                    .to_owned(),
                runtime.navigation.key(),
                owner,
                None,
                size,
                String::new(),
            ))
        };
        let mut pending = None;
        let cancel_menu = menu(&runtime);
        finish_zoxide_menu(
            cancel_menu,
            zoxide::Action::Cancel,
            &mut runtime,
            &mut pending,
        );
        assert!(pending.is_none());
        assert_eq!(
            runtime
                .navigation
                .app
                .entries
                .as_ref()
                .unwrap()
                .pick_query_focus(),
            checkpoint
        );
        for root in [
            destination.clone(),
            destination.clone(),
            fixture.root.clone(),
        ] {
            let jump_menu = menu(&runtime);
            finish_zoxide_menu(
                jump_menu,
                zoxide::Action::Accept {
                    policy: policy(root.clone()),
                    root: root.clone(),
                },
                &mut runtime,
                &mut pending,
            );
            settle(&mut runtime, pending.take().unwrap());
            assert_eq!(runtime.navigation.selected_window_ref(), owner);
            let entries = runtime.navigation.app.entries.as_ref().unwrap();
            assert_eq!(entries.root(), root);
            assert_eq!(entries.minibuffer_prompt().unwrap().query, "");
            assert!(
                runtime
                    .navigation
                    .primary
                    .pick_invocation
                    .as_ref()
                    .unwrap()
                    .handles_enter(entries),
                "the focused externally chosen root is an acceptable directory target"
            );
            let collection = runtime
                .navigation
                .primary
                .selection_session
                .as_ref()
                .unwrap();
            assert_eq!(collection.id(), collection_id);
            assert_eq!(collection.owner(), owner);
            assert_eq!(collection.members().len(), 1);
            assert_eq!(collection.members()[0].target, candidate.target);
            assert!(!runtime
                .navigation
                .primary
                .pick_invocation
                .as_ref()
                .unwrap()
                .pending());
        }
        assert!(pick_invocation::request(&mut runtime.navigation, true).is_none());
        let due = Instant::now() + Duration::from_secs(10);
        let accepted = loop {
            if let Some(crate::pick::Outcome::Accepted(accepted)) =
                pick_invocation::poll(&mut runtime.navigation, true)
            {
                break accepted;
            }
            assert!(Instant::now() < due);
            std::thread::sleep(Duration::from_millis(1));
        };
        let mut expected = candidate
            .target
            .path()
            .as_os_str()
            .as_encoded_bytes()
            .to_vec();
        expected.push(0);
        assert_eq!(accepted.bytes, expected);
    }

    #[test]
    fn entry_replacement_revokes_explicit_standalone_deferred_acceptance() {
        let fixture = Fixture::new("zoxide-deferred");
        let mut runtime = session(&fixture, 100);
        runtime.frame.input.deferred_command = Some(ViewCommand::PickerAccept);
        runtime.frame.input.deferred_event = Some(InputEvent::synthetic(Event::Key(
            KeyEvent::new(KeyCode::Null, KeyModifiers::NONE),
        )));
        runtime.cancel_entry_acceptance();
        assert!(runtime.frame.input.deferred_command.is_none());
        assert!(runtime.frame.input.deferred_event.is_none());
    }

    fn session_with_minimum(fixture: &Fixture, width: usize, minimum: usize) -> SessionRuntime {
        session_on(fixture, "a.org", width, minimum)
    }

    fn session_on(fixture: &Fixture, file: &str, width: usize, minimum: usize) -> SessionRuntime {
        let document = fixture.document(file, width);
        let mut navigation = Navigation::new(document.app, None, false, fixture.path(file));
        navigation.switched_source = document.source;
        let mut frame = frame_with_minimum(0, width, minimum);
        frame.display.requested.height = 30;
        frame.display.surface = ScreenSize { width, height: 30 };
        let mut session = SessionRuntime {
            editor: Default::default(),
            navigation_defaults: std::sync::Arc::new(crate::resource::NavigationContext {
                directory: fixture.path(""),
                project_root: None,
            }),
            navigation,
            frontend: None,
            messages: MessageLog::default(),
            file_monitor: file_monitor::FileMonitor::default(),
            frame,
        };
        session.lay_out_windows(ScreenSize { width, height: 30 });
        session
    }

    #[test]
    fn displayed_resource_lookup_reuses_live_windows_and_ignores_buried_buffers() {
        for width in [54, 100] {
            let fixture = Fixture::new("displayed-stats-resource");
            let mut runtime = session_with_minimum(&fixture, width, 10);
            let source_window = runtime.navigation.selected_window_ref();
            let source_path = runtime.navigation.current_path.clone();
            let stats_path = Path::new(crate::mode::INTERACTION_STATS_PATH);
            assert_eq!(
                runtime.navigation.window_showing_resource(stats_path, None),
                None
            );
            assert!(runtime.split_window(window::Axis::Rows));
            let stats_window = runtime
                .frame
                .selection
                .windows()
                .next(source_window.window)
                .unwrap();
            assert!(runtime.select_window(stats_window));
            let first = super::super::interaction_statistics::Snapshot {
                version: 1,
                projection: crate::document::Projection::plain(
                    "* Interaction latency\nOriginal snapshot\n".into(),
                ),
            };
            let mut data = crate::mode::SessionData::with_log(&runtime.messages);
            data.interaction_statistics = Some((first.version, &first.projection));
            runtime.navigation.open_generated(
                stats_path,
                &data,
                runtime.frame.display.requested.width,
                runtime.frame.display.requested.height,
            );
            let stats_reference = runtime.navigation.selected_window_ref();
            assert_eq!(
                runtime.navigation.window_showing_resource(stats_path, None),
                Some(stats_reference)
            );
            assert!(runtime.select_window(source_window.window));
            if runtime.navigation.staging() {
                land_stage(&mut runtime);
            }
            let source_point = runtime.navigation.app.cursor;
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..256 {
                    assert_eq!(
                        runtime.navigation.window_showing_resource(stats_path, None),
                        Some(stats_reference)
                    );
                    assert_eq!(
                        runtime
                            .navigation
                            .window_showing_resource(stats_path, Some("other-revision")),
                        None
                    );
                }
            });
            assert_eq!(allocations, 0);
            assert!(runtime.select_window(stats_reference.window));
            let second = super::super::interaction_statistics::Snapshot {
                version: 2,
                projection: crate::document::Projection::plain(
                    "* Interaction latency\nRefreshed snapshot\n".into(),
                ),
            };
            let mut data = crate::mode::SessionData::with_log(&runtime.messages);
            data.interaction_statistics = Some((second.version, &second.projection));
            assert!(runtime.navigation.refresh_generated(&data));
            assert!(runtime.navigation.app.source.contains("Refreshed snapshot"));
            assert_eq!(runtime.frame.selection.windows().len(), 2);
            assert!(runtime.select_window(source_window.window));
            if runtime.navigation.staging() {
                land_stage(&mut runtime);
            }
            assert_eq!(runtime.navigation.current_path, source_path);
            assert_eq!(runtime.navigation.app.cursor, source_point);
            assert!(runtime.select_window(stats_reference.window));
            runtime.delete_selected_window(false);
            assert_eq!(
                runtime.navigation.window_showing_resource(stats_path, None),
                None
            );
        }
    }

    /// `x b` lists the buffers of every live window in frame tree order,
    /// including a window a phone-width terminal suspends.
    #[test]
    fn buffer_list_includes_a_window_a_narrow_frame_suspends() {
        let fixture = Fixture::new("suspended-buffer-list");
        let mut runtime = session(&fixture, 100);
        let left = runtime.frame.selection.selected();
        assert!(runtime.split_window(window::Axis::Columns));
        let right = runtime.frame.selection.windows().next(left).unwrap();
        assert!(runtime.select_window(right));
        show(&mut runtime, &fixture, "b.org");
        assert!(runtime.select_window(left));
        if runtime.navigation.staging() {
            land_stage(&mut runtime);
        }
        let (a, b) = (fixture.path("a.org"), fixture.path("b.org"));
        assert_eq!(runtime.buffer_list().paths(), [a.clone(), b.clone()]);
        runtime.lay_out_windows(ScreenSize {
            width: 54,
            height: 30,
        });
        assert_eq!(runtime.frame.display.leaves.len(), 1);
        assert_eq!(runtime.frame.selection.windows().len(), 2);
        assert_eq!(runtime.buffer_list().paths(), [a, b]);
    }

    /// What the event loop's resize path does for the selected view.
    fn refit(session: &mut SessionRuntime) {
        let size = session.frame.display.requested;
        session.navigation.window_mut().fit(size.width, size.height);
    }

    fn echo(session: &SessionRuntime) -> String {
        session
            .navigation
            .app
            .echo_message
            .as_ref()
            .map_or_else(String::new, |echo| echo.to_string())
    }

    fn show(session: &mut SessionRuntime, fixture: &Fixture, file: &str) {
        let width = session.frame.display.requested.width;
        let key = (fixture.path(file), None);
        let next = navigation::Buffer::Document(Box::new(fixture.document(file, width)));
        session
            .navigation
            .switch_buffer(key, next, navigation::Leave::BACK);
    }

    fn arrow_fixture(fixture: &Fixture) -> PathBuf {
        let path = fixture.path("arrows.rs");
        let mut source = String::from("fn arrows() {\n");
        for row in 0..180 {
            match row % 4 {
                0 => source.push_str(&format!("    let item_{row} = \"界 λ\";\n")),
                1 => source.push_str(&format!("    item_{row};\n")),
                2 => source.push('\n'),
                _ => source.push_str(&format!("    // row {row} has a short tail\n")),
            }
        }
        source.push_str("}\n");
        fs::write(&path, source).unwrap();
        path
    }

    fn run_cursor_fixture(
        runtime: &mut SessionRuntime,
        command: ViewCommand,
        key: Option<KeyEvent>,
    ) {
        runtime.frame.input.admit_controller();
        super::super::cursor_dispatch::run(runtime, command, key);
    }

    fn rust_session(fixture: &Fixture, width: usize) -> SessionRuntime {
        rust_session_from_path(fixture, width, arrow_fixture(fixture))
    }

    fn rust_session_from_path(fixture: &Fixture, width: usize, path: PathBuf) -> SessionRuntime {
        let mut navigation = Navigation::new_initial(
            App::new("", &path, width, 30),
            None,
            false,
            path.clone(),
            true,
        );
        let link = FileLink {
            path,
            revision: None,
            line: Some(1),
            search: None,
            column: None,
        };
        let mut view = SourceView::open(&link, width, 30).unwrap();
        // Until the outline arrives the view has no header row, so its body
        // is one row taller. Installing it later would change the layout
        // under a test's motion at whatever moment the outline worker
        // finished, so settle both before the first presentation.
        view.wait_for_outline();
        view.wait_until("first source viewport", SourceView::first_viewport_ready);
        navigation.install_initial_source(view);

        let mut frame = frame_with_minimum(0, width, TEST_MINIMUM);
        frame
            .input
            .keymap
            .set_modes(&crate::mode::RUST_MODE, &[], &[]);
        frame.display.requested.height = 30;
        frame.display.surface = ScreenSize { width, height: 30 };
        let mut session = SessionRuntime {
            editor: Default::default(),
            navigation_defaults: std::sync::Arc::new(crate::resource::NavigationContext {
                directory: fixture.path(""),
                project_root: None,
            }),
            navigation,
            frontend: None,
            messages: MessageLog::default(),
            file_monitor: file_monitor::FileMonitor::default(),
            frame,
        };
        session.lay_out_windows(ScreenSize { width, height: 30 });
        session
    }

    /// Draw through the active window's shared paint interface and admit its
    /// actual cells only after the presenter accepts the complete frame.
    fn present_cursor_frame(session: &mut SessionRuntime, width: usize) {
        if let Some(view) = session.navigation.source_view.as_mut() {
            view.wait_until("cursor viewport rows", SourceView::first_viewport_ready);
        }
        let layout = session
            .navigation
            .source_view
            .as_ref()
            .map_or_else(
                || session.navigation.app.frame_layout(),
                SourceView::frame_layout,
            )
            .placed(window::Placement {
                x: 0,
                frame_width: width,
            });
        session.frame.display.canvas.begin_frame(width, 30);
        let runtime = session
            .navigation
            .displayed_identity
            .as_ref()
            .and_then(buffer_store::ProviderIdentity::runtime)
            .expect("the displayed buffer is registered");
        assert_eq!(session.navigation.selected_id, Some(runtime.buffer));
        session.frame.display.canvas.positions.buffer = Some(runtime.buffer);
        // As `window::draw_windows` does for the selected window.
        if let Some(view) = session.navigation.source_view.as_mut() {
            window::WindowPaint::reconcile_cursor(view, layout, Some(runtime.buffer));
        } else {
            window::WindowPaint::reconcile_cursor(
                &mut session.navigation.app,
                layout,
                Some(runtime.buffer),
            );
        }
        if let Some(view) = session.navigation.source_view.as_mut() {
            view.draw_in(&mut session.frame.display.canvas, layout, Instant::now())
                .unwrap();
        } else {
            session
                .navigation
                .app
                .draw_in(&mut session.frame.display.canvas, layout)
                .unwrap();
        }
        session
            .frame
            .display
            .presenter
            .present(&mut Vec::new(), &mut session.frame.display.canvas)
            .unwrap();
        assert!(session.frame.display.presenter.presented_serial().is_some());
        session.frame.display.presented = layout;
        let witness = session.navigation.position_witness(layout).unwrap();
        assert!(session.frame.display.canvas.positions.current(&witness));
    }

    #[test]
    fn rejected_interactions_capture_owner_projection_and_repeat_without_info_copies() {
        use super::super::interaction_diagnostics::{self, Reason};
        use super::super::message_log::{EntryKind, Level};
        let fixture = Fixture::new("rejection-context");
        let mut runtime = session_with_minimum(&fixture, 100, 10);
        present_cursor_frame(&mut runtime, 100);
        let message = "Cursor movement is unavailable for this content.";
        for _ in 0..2 {
            interaction_diagnostics::reject(
                &mut runtime,
                ViewCommand::ForwardChar,
                Reason::PointUnprovedAfterRefresh,
                message,
                None,
            );
            runtime.messages.note_echo(message, EchoKind::Logged);
        }
        assert_eq!(
            runtime.messages.entry_count(),
            2,
            "each rejected command logs exactly once"
        );
        for entry in runtime.messages.entries() {
            assert_eq!(entry.level, Level::Error);
            let EntryKind::InteractionRejected(report) = &entry.kind else {
                panic!("typed rejection required");
            };
            assert_eq!(report.command, "core/forward-char");
            assert_eq!(report.file, fixture.path("a.org"));
            assert_eq!(report.mode, "core/org-mode");
            assert_eq!(report.context["projection"]["accepted_current"], true);
            assert_eq!(report.context["projection"]["same_snapshot"], true);
            assert!(report.context["selected_window"].is_string());
            assert!(report.context["displayed_runtime"].is_string());
            assert!(report.context["view"]["rows"]["point"].is_number());
        }
        let before = runtime.messages.org_source();
        assert!(before.contains("point_unproved_after_refresh"));
        assert!(!before.contains("* INFO"));
        runtime.frame.display.canvas.positions.failed();
        let report = interaction_diagnostics::Report::capture(
            &runtime,
            ViewCommand::StoreLink,
            Reason::StoreLink("Point has no file position yet"),
            "Point has no file position yet",
            None,
        );
        assert_eq!(report.context["projection"]["accepted_current"], false);
        assert_eq!(report.command, "core/store-link");
    }

    #[test]
    fn cursor_dispatch_logs_unproved_point_once_after_its_single_refresh() {
        use super::super::interaction_diagnostics::Reason;
        use super::super::message_log::EntryKind;
        let fixture = Fixture::new("rejected-dispatch");
        let mut runtime = session_with_minimum(&fixture, 100, 10);
        present_cursor_frame(&mut runtime, 100);
        runtime.navigation.app.visual_point = None;
        let before = cursor_hit(&runtime);
        let witness = runtime
            .navigation
            .position_witness(runtime.frame.display.presented)
            .unwrap();
        // A producer admitted its owner but supplied no glyph correspondence.
        // This is valid presentation state and must produce a bounded rejection.
        let cells = &mut runtime.frame.display.canvas.positions;
        cells.begin(100, 30);
        cells.owner(&witness);
        cells.completed();
        let count = runtime.messages.entry_count();
        run_cursor_fixture(&mut runtime, ViewCommand::ForwardChar, None);
        assert!(runtime.frame.input.pending_cursor.is_some());
        assert_eq!(runtime.messages.entry_count(), count);
        run_cursor_fixture(&mut runtime, ViewCommand::ForwardChar, None);
        assert!(runtime.frame.input.pending_cursor.is_none());
        assert_eq!(runtime.messages.entry_count(), count + 1);
        assert_eq!(cursor_hit(&runtime), before);
        let EntryKind::InteractionRejected(report) =
            &runtime.messages.entries().last().unwrap().kind
        else {
            panic!("typed rejection required");
        };
        assert_eq!(report.reason, Reason::PointUnprovedAfterRefresh);
        assert_eq!(report.context["pending"]["refreshed"], true);
        assert_eq!(report.context["projection"]["accepted_current"], true);
    }

    fn set_cursor_to_edge(session: &mut SessionRuntime, forward: bool) {
        let set = |session: &mut SessionRuntime, rows| {
            if let Some(view) = session.navigation.source_view.as_mut() {
                motion::PointMotion::set_window_rows(view, rows, motion::Moved::Point);
            } else {
                motion::PointMotion::set_window_rows(
                    &mut session.navigation.app,
                    rows,
                    motion::Moved::Point,
                );
            }
        };
        // Away from the top of the file the window has its header, which
        // covers its first logical row and leaves one body row fewer: set
        // the drawn top again in that layout, then read its height.
        for _ in 0..2 {
            let mut rows = cursor_rows(session);
            rows.top = if forward { 12 } else { 24 };
            // Point must stay drawn, or the window moves to show it.
            rows.point = rows.top as usize;
            set(session, rows);
        }
        let mut rows = cursor_rows(session);
        rows.point = if forward {
            rows.top as usize + rows.height.saturating_sub(1)
        } else {
            rows.top as usize
        };
        set(session, rows);
    }

    fn cursor_rows(session: &SessionRuntime) -> motion::WindowRows {
        if let Some(view) = session.navigation.source_view.as_ref() {
            motion::PointMotion::window_rows(view)
        } else {
            motion::PointMotion::window_rows(&session.navigation.app)
        }
    }

    fn cursor_hit(session: &SessionRuntime) -> Option<cell_map::Hit> {
        if let Some(view) = session.navigation.source_view.as_ref() {
            motion::CursorWindow::character_hit(view)
        } else {
            motion::CursorWindow::character_hit(&session.navigation.app)
        }
    }

    fn cursor_goal(session: &SessionRuntime) -> Option<usize> {
        if let Some(view) = session.navigation.source_view.as_ref() {
            motion::CursorWindow::visual_point(view).and_then(|point| point.goal_column)
        } else {
            motion::CursorWindow::visual_point(&session.navigation.app)
                .and_then(|point| point.goal_column)
        }
    }

    fn arrow_key(forward: bool, kind: KeyEventKind) -> KeyEvent {
        KeyEvent::new_with_kind(
            if forward { KeyCode::Down } else { KeyCode::Up },
            KeyModifiers::NONE,
            kind,
        )
    }

    fn dispatch_and_drain(session: &mut SessionRuntime, command: ViewCommand, key: KeyEvent) {
        run_cursor_fixture(session, command, Some(key));
        for _ in 0..16 {
            present_cursor_frame(session, session.frame.display.requested.width);
            let Some(pending) = session
                .frame
                .input
                .pending_cursor
                .as_ref()
                .map(|pending| pending.command)
            else {
                return;
            };
            run_cursor_fixture(session, pending, None);
        }
        panic!("cursor continuation did not settle");
    }

    fn cursor_test_session(fixture: &Fixture, width: usize, source: bool) -> SessionRuntime {
        if source {
            rust_session(fixture, width)
        } else {
            session(fixture, width)
        }
    }

    fn offset_cursor_cells(session: &mut SessionRuntime, count: usize) {
        let mut previous = cursor_hit(session);
        for _ in 0..count {
            run_cursor_fixture(session, ViewCommand::ForwardChar, None);
            let current = cursor_hit(session);
            assert_ne!(
                current, previous,
                "the offset key must move on presented cells"
            );
            previous = current;
        }
    }

    fn move_from_edge(
        session: &mut SessionRuntime,
        width: usize,
        forward: bool,
        count: usize,
        horizontal_cells: usize,
    ) {
        set_cursor_to_edge(session, forward);
        present_cursor_frame(session, width);
        offset_cursor_cells(session, horizontal_cells);
        let command = if forward {
            ViewCommand::LineDown
        } else {
            ViewCommand::LineUp
        };
        for _ in 0..count {
            dispatch_and_drain(session, command, arrow_key(forward, KeyEventKind::Press));
        }
    }

    fn cursor_state(
        session: &SessionRuntime,
    ) -> (motion::WindowRows, Option<cell_map::Hit>, Option<usize>) {
        (
            cursor_rows(session),
            cursor_hit(session),
            cursor_goal(session),
        )
    }

    #[test]
    fn queued_edge_arrows_match_ordered_steps_after_real_presentations() {
        let fixture = Fixture::new("cursor-edge-batch");
        for source in [false, true] {
            for width in [100, 54] {
                for forward in [false, true] {
                    let count = 8;
                    let command = if forward {
                        ViewCommand::LineDown
                    } else {
                        ViewCommand::LineUp
                    };
                    let mut ordered = cursor_test_session(&fixture, width, source);
                    let horizontal_cells = usize::from(source && width == 54) * 6;
                    move_from_edge(&mut ordered, width, forward, count, horizontal_cells);
                    let expected = cursor_state(&ordered);

                    let mut batched = cursor_test_session(&fixture, width, source);
                    set_cursor_to_edge(&mut batched, forward);
                    present_cursor_frame(&mut batched, width);
                    offset_cursor_cells(&mut batched, horizontal_cells);
                    for index in 1..count {
                        let kind = if index % 2 == 0 {
                            KeyEventKind::Press
                        } else {
                            KeyEventKind::Repeat
                        };
                        batched
                            .frame
                            .input
                            .typeahead
                            .push_back(InputEvent::synthetic(Event::Key(arrow_key(forward, kind))));
                    }
                    dispatch_and_drain(
                        &mut batched,
                        command,
                        arrow_key(forward, KeyEventKind::Press),
                    );
                    assert!(
                        batched.frame.input.typeahead.is_empty(),
                        "contiguous batch left events queued: source={source}, width={width}, forward={forward}"
                    );
                    assert_eq!(
                        cursor_state(&batched),
                        expected,
                        "ordered and batched motion differ: source={source}, width={width}, forward={forward}"
                    );
                }
            }
        }
    }

    #[test]
    fn staged_edge_arrows_replay_the_original_event_and_batch_followers() {
        let fixture = Fixture::new("cursor-stage-edge-batch");
        for width in [100, 54] {
            for forward in [false, true] {
                for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
                    let command = if forward {
                        ViewCommand::LineDown
                    } else {
                        ViewCommand::LineUp
                    };
                    let count = 8;
                    let mut ordered = session(&fixture, width);
                    move_from_edge(&mut ordered, width, forward, count, 0);
                    let expected = cursor_state(&ordered);

                    let mut waited = session(&fixture, width);
                    set_cursor_to_edge(&mut waited, forward);
                    present_cursor_frame(&mut waited, width);
                    let (_sender, receiver) =
                        crate::worker::ui_channel(crate::wake::WORKER_RESULTS);
                    waited.navigation.stage_rx = Some(receiver.into());
                    let mut original = arrow_key(forward, kind);
                    original.state = crossterm::event::KeyEventState::CAPS_LOCK;
                    for _ in 1..count {
                        waited
                            .frame
                            .input
                            .typeahead
                            .push_back(InputEvent::synthetic(Event::Key(arrow_key(
                                forward,
                                KeyEventKind::Repeat,
                            ))));
                    }
                    let (_, allocations) = crate::alloc_count::count_allocations(|| {
                        run_cursor_fixture(&mut waited, command, Some(original));
                        cursor_dispatch::replay_stage_command(&mut waited);
                    });
                    assert_eq!(allocations, 0, "stage admission and blocked replay");
                    assert_eq!(waited.navigation.stage_wait, Some(command));
                    assert!(waited.frame.input.deferred_event.is_none());
                    assert!(waited.frame.input.pending_cursor.is_none());
                    assert_eq!(waited.frame.input.typeahead.len(), count - 1);

                    // Adoption releases the wait; replay uses the event-loop adapter.
                    waited.navigation.stage_rx = None;
                    let (_, allocations) = crate::alloc_count::count_allocations(|| {
                        cursor_dispatch::replay_stage_command(&mut waited);
                    });
                    assert_eq!(allocations, 0, "landed stage replay");
                    assert_eq!(waited.frame.input.deferred_command.take(), Some(command));
                    let mut replay = waited.frame.input.deferred_event.take().unwrap();
                    assert_eq!(replay.event, Event::Key(original));
                    assert!(replay.stamp.is_none());
                    let permit = replay
                        .take_cursor_publication()
                        .expect("stage transfers original admission");
                    assert!(replay.take_cursor_publication().is_none());
                    assert!(matches!(
                        waited.frame.input.cursor_publication,
                        super::super::frame_present::CursorPublicationState::None
                    ));
                    // The event-loop admission takes the transferred token;
                    // neither the stage nor a synthetic replay mints another.
                    replay.restore_cursor_publication(permit);
                    waited.frame.input.admit_input(&mut replay);
                    assert!(waited.frame.input.current_cursor_publication.is_some());
                    assert!(waited.navigation.stage_wait.is_none());
                    dispatch_and_drain(&mut waited, command, original);
                    assert!(waited.frame.input.typeahead.is_empty());
                    assert_eq!(cursor_state(&waited), expected,
                        "staged and ordered edge motion differ: width={width}, forward={forward}, kind={kind:?}");
                }
            }
        }
    }

    #[test]
    fn stage_window_replay_keeps_modifiers_and_clears_the_event() {
        let fixture = Fixture::new("window-stage-key");
        let mut runtime = session(&fixture, 100);
        let original =
            KeyEvent::new_with_kind(KeyCode::Char('o'), KeyModifiers::ALT, KeyEventKind::Repeat);
        runtime
            .navigation
            .wait_for_stage(ViewCommand::OtherWindow, Some(original));
        cursor_dispatch::replay_stage_command(&mut runtime);
        assert_eq!(
            runtime.frame.input.deferred_command.take(),
            Some(ViewCommand::OtherWindow)
        );
        assert_eq!(
            runtime.frame.input.deferred_event.take(),
            Some(InputEvent::synthetic(Event::Key(original)))
        );
        assert!(runtime.navigation.take_stage_wait().is_none());
        runtime
            .navigation
            .wait_for_stage(ViewCommand::OtherWindow, None);
        cursor_dispatch::replay_stage_command(&mut runtime);
        assert!(runtime.frame.input.has_deferred_input());
        assert_eq!(runtime.frame.input.deferred_event, None);
        let (command, allocations) =
            crate::alloc_count::count_allocations(|| runtime.frame.input.take_unkeyed_command());
        assert_eq!(command, Some(ViewCommand::OtherWindow));
        assert_eq!(allocations, 0);
        assert!(!runtime.frame.input.has_deferred_input());
    }

    #[test]
    fn cursor_batches_stop_at_release_direction_prefix_modifier_and_click_barriers() {
        let fixture = Fixture::new("cursor-edge-barriers");
        let prefix = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL);
        let mut keymap = Keymap::document_defaults();
        keymap.set_modes(&crate::mode::ORG_MODE, &[], &[]);
        assert_eq!(keymap.resolve_single(prefix), keymap::Resolution::Prefix);
        let barriers = [
            Event::Key(arrow_key(true, KeyEventKind::Release)),
            Event::Key(arrow_key(false, KeyEventKind::Press)),
            Event::Key(prefix),
            Event::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::ALT)),
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 2,
                row: 2,
                modifiers: KeyModifiers::NONE,
            }),
        ];
        for barrier in barriers {
            let mut session = cursor_test_session(&fixture, 100, false);
            set_cursor_to_edge(&mut session, true);
            present_cursor_frame(&mut session, 100);
            session
                .frame
                .input
                .typeahead
                .push_back(InputEvent::synthetic(Event::Key(arrow_key(
                    true,
                    KeyEventKind::Press,
                ))));
            session
                .frame
                .input
                .typeahead
                .push_back(InputEvent::synthetic(Event::Key(arrow_key(
                    true,
                    KeyEventKind::Repeat,
                ))));
            session
                .frame
                .input
                .typeahead
                .push_back(InputEvent::synthetic(barrier.clone()));
            dispatch_and_drain(
                &mut session,
                ViewCommand::LineDown,
                arrow_key(true, KeyEventKind::Press),
            );
            assert_eq!(
                session.frame.input.typeahead.front(),
                Some(&InputEvent::synthetic(barrier.clone())),
                "a held-key barrier was consumed: {barrier:?}"
            );
            assert_eq!(session.frame.input.typeahead.len(), 1);
        }
    }

    #[test]
    fn cursor_batch_rejects_a_pending_replay_after_the_buffer_owner_changes() {
        let fixture = Fixture::new("cursor-edge-owner");
        let mut session = session(&fixture, 100);
        set_cursor_to_edge(&mut session, true);
        present_cursor_frame(&mut session, 100);
        run_cursor_fixture(
            &mut session,
            ViewCommand::LineDown,
            Some(arrow_key(true, KeyEventKind::Press)),
        );
        assert!(session.frame.input.pending_cursor.is_some());

        show(&mut session, &fixture, "b.org");
        present_cursor_frame(&mut session, 100);
        let before = cursor_state(&session);
        run_cursor_fixture(&mut session, ViewCommand::LineDown, None);
        assert_eq!(cursor_state(&session), before);
        assert!(session.frame.input.pending_cursor.is_none());
    }

    #[test]
    fn cursor_replay_consumes_a_follower_before_requesting_the_next_viewport() {
        let fixture = Fixture::new("cursor-edge-replay");
        let mut ordered = session(&fixture, 100);
        move_from_edge(&mut ordered, 100, true, 7, 0);
        let expected = cursor_state(&ordered);

        let mut batched = session(&fixture, 100);
        set_cursor_to_edge(&mut batched, true);
        present_cursor_frame(&mut batched, 100);
        run_cursor_fixture(
            &mut batched,
            ViewCommand::LineDown,
            Some(arrow_key(true, KeyEventKind::Press)),
        );
        assert!(batched.frame.input.pending_cursor.is_some());
        present_cursor_frame(&mut batched, 100);
        for _ in 0..6 {
            batched
                .frame
                .input
                .typeahead
                .push_back(InputEvent::synthetic(Event::Key(arrow_key(
                    true,
                    KeyEventKind::Repeat,
                ))));
        }

        let before_replay = cursor_hit(&batched);
        run_cursor_fixture(&mut batched, ViewCommand::LineDown, None);
        assert!(batched.frame.input.pending_cursor.is_some());
        assert_ne!(
            cursor_hit(&batched),
            before_replay,
            "the first continuation step lands"
        );
        assert_eq!(batched.frame.input.typeahead.len(), 5);
        for _ in 0..16 {
            present_cursor_frame(&mut batched, 100);
            let Some(pending) = batched
                .frame
                .input
                .pending_cursor
                .as_ref()
                .map(|pending| pending.command)
            else {
                break;
            };
            run_cursor_fixture(&mut batched, pending, None);
        }
        assert!(batched.frame.input.pending_cursor.is_none());
        assert!(batched.frame.input.typeahead.is_empty());
        assert_eq!(cursor_state(&batched), expected);
    }

    #[test]
    fn a_pending_cursor_batch_rechecks_the_original_key_binding() {
        let fixture = Fixture::new("cursor-edge-rebind");
        let mut session = session(&fixture, 100);
        set_cursor_to_edge(&mut session, true);
        present_cursor_frame(&mut session, 100);
        for _ in 0..2 {
            session
                .frame
                .input
                .typeahead
                .push_back(InputEvent::synthetic(Event::Key(arrow_key(
                    true,
                    KeyEventKind::Repeat,
                ))));
        }
        run_cursor_fixture(
            &mut session,
            ViewCommand::LineDown,
            Some(arrow_key(true, KeyEventKind::Press)),
        );
        assert!(session.frame.input.pending_cursor.is_some());
        assert_eq!(
            session
                .frame
                .input
                .keymap
                .resolve_single(arrow_key(true, KeyEventKind::Repeat)),
            keymap::Resolution::Command(keymap::Command::LineDown)
        );
        session
            .frame
            .input
            .keymap
            .bind_kbd_in(
                keymap::Scope::Major(crate::mode::ORG_MODE.name),
                "<down>",
                keymap::Command::PageDown,
            )
            .unwrap();
        assert_eq!(
            session
                .frame
                .input
                .keymap
                .resolve_single(arrow_key(true, KeyEventKind::Repeat)),
            keymap::Resolution::Command(keymap::Command::PageDown)
        );
        present_cursor_frame(&mut session, 100);
        run_cursor_fixture(&mut session, ViewCommand::LineDown, None);
        assert_eq!(session.frame.input.typeahead.len(), 2);
        assert!(session.frame.input.pending_cursor.is_none());
    }

    /// Point inside a body that OVERVIEW hides, folded to OVERVIEW and drawn,
    /// so a visible proxy holds the parked content anchor.
    fn parked_in_overview(fixture: &Fixture, width: usize) -> (SessionRuntime, OutlineDocument) {
        let path = fixture.path("a.org");
        let raw = fs::read_to_string(&path).unwrap();
        let document = OutlineDocument::from_source(&crate::mode::ORG_MODE, &raw, &path);
        let mut session = session(fixture, width);
        present_cursor_frame(&mut session, width);
        motion::CursorWindow::put_character_point(
            &mut session.navigation.app,
            raw.find("Alpha paragraph 30").unwrap(),
        );
        present_cursor_frame(&mut session, width);
        let screen = ScreenSize { width, height: 30 };
        visibility_dispatch::run_visibility_command(
            &mut session.navigation,
            &document,
            None,
            ViewCommand::OrgShifttab,
            screen,
            None,
        );
        assert_eq!(echo(&session), "OVERVIEW");
        present_cursor_frame(&mut session, width);
        (session, document)
    }

    #[test]
    fn a_motion_batched_after_an_unfold_moves_as_when_given_apart() {
        let fixture = Fixture::new("cursor-unfold-batch");
        for width in [100, 54] {
            for unfold in [ViewCommand::OrgShifttab, ViewCommand::FoldLevel(0)] {
                let screen = ScreenSize { width, height: 30 };
                let down = arrow_key(true, KeyEventKind::Press);

                let (mut apart, document) = parked_in_overview(&fixture, width);
                visibility_dispatch::run_visibility_command(
                    &mut apart.navigation,
                    &document,
                    None,
                    unfold,
                    screen,
                    None,
                );
                present_cursor_frame(&mut apart, width);
                let revealed = cursor_hit(&apart);
                dispatch_and_drain(&mut apart, ViewCommand::LineDown, down);
                let expected = cursor_state(&apart);
                assert_ne!(
                    expected.1, revealed,
                    "Down given apart moves point: width={width}, {unfold:?}"
                );

                let (mut batched, document) = parked_in_overview(&fixture, width);
                visibility_dispatch::run_visibility_command(
                    &mut batched.navigation,
                    &document,
                    None,
                    unfold,
                    screen,
                    None,
                );
                dispatch_and_drain(&mut batched, ViewCommand::LineDown, down);
                assert_eq!(
                    cursor_state(&batched),
                    expected,
                    "Down batched after the unfold differs: width={width}, {unfold:?}"
                );
            }
        }
    }

    /// What the event loop does while a stage is out: adopt it once it lands.
    fn land_stage(session: &mut SessionRuntime) {
        assert!(session.navigation.staging(), "the fold change stages");
        for _ in 0..20_000 {
            match preparation::advance_stage(
                &mut session.navigation.stage_rx,
                &mut session.navigation.app,
            ) {
                preparation::StageStep::Installed { done: true } => {
                    settle_fold_return(&mut session.navigation);
                    return;
                }
                preparation::StageStep::Pending | preparation::StageStep::Installed { .. } => {
                    std::thread::sleep(Duration::from_micros(500));
                }
                _ => panic!("the stage did not land"),
            }
        }
        panic!("the stage did not land in time");
    }

    #[test]
    fn a_motion_given_while_an_unfold_stages_waits_for_it() {
        let fixture = Fixture::new("cursor-unfold-stage");
        let mut text = String::new();
        for line in 0..2400 {
            text.push_str(&format!(
                "* Heading {line}\nParagraph {line} long enough to stage.\n\n"
            ));
        }
        assert!(text.len() > 64 * 1024, "large enough to stage fold changes");
        fs::write(fixture.path("big.org"), &text).unwrap();
        let document =
            OutlineDocument::from_source(&crate::mode::ORG_MODE, &text, &fixture.path("big.org"));
        for width in [100, 54] {
            let screen = ScreenSize { width, height: 30 };
            let shifttab = |session: &mut SessionRuntime| {
                visibility_dispatch::run_visibility_command(
                    &mut session.navigation,
                    &document,
                    None,
                    ViewCommand::OrgShifttab,
                    screen,
                    None,
                );
            };
            let overview = |shifttab: &dyn Fn(&mut SessionRuntime)| {
                let mut session = session_on(&fixture, "big.org", width, TEST_MINIMUM);
                present_cursor_frame(&mut session, width);
                motion::CursorWindow::put_character_point(
                    &mut session.navigation.app,
                    text.find("Paragraph 1200").unwrap(),
                );
                present_cursor_frame(&mut session, width);
                shifttab(&mut session);
                assert_eq!(echo(&session), "OVERVIEW");
                land_stage(&mut session);
                present_cursor_frame(&mut session, width);
                session
            };
            let down = arrow_key(true, KeyEventKind::Press);

            let mut apart = overview(&shifttab);
            shifttab(&mut apart);
            land_stage(&mut apart);
            present_cursor_frame(&mut apart, width);
            let revealed = cursor_hit(&apart);
            dispatch_and_drain(&mut apart, ViewCommand::LineDown, down);
            let expected = cursor_state(&apart);
            assert_ne!(expected.1, revealed, "Down given apart moves point");

            let mut batched = overview(&shifttab);
            shifttab(&mut batched);
            run_cursor_fixture(&mut batched, ViewCommand::LineDown, Some(down));
            assert_eq!(batched.navigation.stage_wait, Some(ViewCommand::LineDown));
            assert!(batched.frame.input.pending_cursor.is_none());
            land_stage(&mut batched);
            // The loop replays the waiting command by name once the stage lands.
            let waiting = batched.navigation.stage_wait.take().unwrap();
            dispatch_and_drain(
                &mut batched,
                waiting,
                KeyEvent::new(KeyCode::Null, KeyModifiers::NONE),
            );
            assert_eq!(
                cursor_state(&batched),
                expected,
                "Down given while the unfold staged differs: width={width}"
            );
        }
    }

    #[test]
    fn warm_cursor_edge_batch_dispatch_allocates_nothing() {
        let fixture = Fixture::new("cursor-edge-alloc");
        let mut session = session(&fixture, 100);
        set_cursor_to_edge(&mut session, true);
        present_cursor_frame(&mut session, 100);
        for _ in 0..6 {
            session
                .frame
                .input
                .typeahead
                .push_back(InputEvent::synthetic(Event::Key(arrow_key(
                    true,
                    KeyEventKind::Repeat,
                ))));
        }
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            run_cursor_fixture(
                &mut session,
                ViewCommand::LineDown,
                Some(arrow_key(true, KeyEventKind::Press)),
            )
        });
        assert_eq!(allocations, 0, "warm cursor batch dispatch");
        present_cursor_frame(&mut session, 100);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            run_cursor_fixture(&mut session, ViewCommand::LineDown, None)
        });
        assert_eq!(allocations, 0, "warm cursor batch replay");
        assert!(session.frame.input.typeahead.is_empty());
        assert!(session.frame.input.pending_cursor.is_none());
    }

    #[test]
    fn split_select_and_delete_keep_each_window_buffer_and_point() {
        for command in [ViewCommand::SplitWindowRight, ViewCommand::SplitWindowBelow] {
            let fixture = Fixture::new("split");
            let mut session = session(&fixture, 101);
            let first = session.frame.selection.selected();
            assert_eq!(session.run_window_command(command), WindowChange::Refit);
            refit(&mut session);
            assert_eq!(session.frame.selection.windows().len(), 2);
            assert_eq!(
                session.frame.selection.selected(),
                first,
                "the original stays selected"
            );
            assert_eq!(
                session.frame.display.requested.width,
                if command == ViewCommand::SplitWindowRight {
                    50
                } else {
                    101
                }
            );
            let second = session.frame.selection.windows().next(first).unwrap();
            // Each window keeps its own point and, after a switch, its own buffer.
            session.navigation.app.cursor = 20;
            session.run_window_command(ViewCommand::OtherWindow);
            assert_eq!(session.frame.selection.selected(), second);
            assert_ne!(session.navigation.app.cursor, 20);
            show(&mut session, &fixture, "b.org");
            assert_eq!(session.navigation.current_path, fixture.path("b.org"));
            assert_eq!(
                session.navigation.app.window_id, second,
                "a newly opened view takes its window's identity"
            );
            session.navigation.app.cursor = 7;
            session.run_window_command(ViewCommand::OtherWindow);
            assert_eq!(session.frame.selection.selected(), first);
            assert_eq!(session.navigation.current_path, fixture.path("a.org"));
            assert_eq!(session.navigation.app.cursor, 20);
            assert_eq!(session.navigation.app.window_id, first);
            session.run_window_command(ViewCommand::OtherWindow);
            assert_eq!(session.navigation.current_path, fixture.path("b.org"));
            assert_eq!(session.navigation.app.cursor, 7);
            assert_eq!(
                session.navigation.app.window_id, second,
                "the view installed on selection keeps its window's identity"
            );
            if session.navigation.staging() {
                land_stage(&mut session);
            }
            // Deleting selects the other window; the deleted handle goes stale.
            session.run_window_command(ViewCommand::DeleteWindow);
            assert_eq!(session.frame.selection.selected(), first);
            assert_eq!(session.navigation.current_path, fixture.path("a.org"));
            assert_eq!(session.frame.display.requested.width, 101);
            assert!(!session.frame.selection.windows().contains(second));
            assert!(session
                .navigation
                .parked_view_mut(window::WindowRef {
                    frame: FrameId(0),
                    window: second,
                })
                .is_none());
            assert!(
                !session.select_window(second),
                "a stale handle selects nothing"
            );
            session.run_window_command(ViewCommand::DeleteWindow);
            assert_eq!(
                echo(&session),
                "Attempt to delete minibuffer or sole ordinary window"
            );
            // The deleted window's buffer stays loaded for a later visit.
            assert!(session
                .navigation
                .buffers
                .contains(&(fixture.path("b.org"), None)));
        }
    }

    #[test]
    fn a_preview_shown_in_the_second_window_names_that_window() {
        // A picker preview (the buffer list's, for one) built its view for
        // the first window; shown in the second, its layout named the first.
        let fixture = Fixture::new("preview-identity");
        let source = fixture.path("preview.rs");
        fs::write(&source, "fn preview_marker() {}\n").unwrap();
        let mut session = session(&fixture, 101);
        session.run_window_command(ViewCommand::SplitWindowBelow);
        refit(&mut session);
        session.run_window_command(ViewCommand::OtherWindow);
        let second = session.frame.selection.selected();
        assert_ne!(second, window::WindowId::FIRST);
        let link = FileLink {
            path: source,
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let size = session.frame.display.requested;
        let view = SourceView::open(&link, size.width, size.height).unwrap();
        assert_eq!(view.window_id, window::WindowId::FIRST);
        let placeholder = App::placeholder(&link.path, size.width, size.height);
        let (origin, _, _) = session
            .navigation
            .replace_window(placeholder, Some(view), None);
        assert_eq!(
            session.navigation.source_view.as_ref().unwrap().window_id,
            second
        );
        let layout = session
            .frame
            .place_selected_layout(session.navigation.window().frame_layout());
        assert_eq!(layout.window, second);
        // Restoring the origin keeps the window's identity too.
        session.navigation.replace_window(origin, None, None);
        assert_eq!(session.navigation.app.window_id, second);
    }

    #[test]
    fn a_refreshed_generated_buffer_keeps_its_window_identity() {
        // C675: `g i` twice in the second window rebuilt the statistics view
        // with the first window's identity; the presented layout then routed
        // a click in the second window to the first one, which left the
        // second window undrawn.
        for command in [ViewCommand::SplitWindowRight, ViewCommand::SplitWindowBelow] {
            let fixture = Fixture::new("generated-identity");
            let mut session = session(&fixture, 101);
            assert_eq!(session.run_window_command(command), WindowChange::Refit);
            refit(&mut session);
            session.run_window_command(ViewCommand::OtherWindow);
            let second = session.frame.selection.selected();
            assert_ne!(second, window::WindowId::FIRST);
            let path = std::path::Path::new(crate::mode::LOG_PATH);
            session.messages.push("first".to_owned());
            let (width, height) = (
                session.frame.display.requested.width,
                session.frame.display.requested.height,
            );
            session.navigation.open_generated(
                path,
                &crate::mode::SessionData::with_log(&session.messages),
                width,
                height,
            );
            assert_eq!(session.navigation.app.window_id, second);
            session.messages.push("second".to_owned());
            assert!(session
                .navigation
                .refresh_generated(&crate::mode::SessionData::with_log(&session.messages)));
            assert_eq!(
                session.navigation.app.window_id, second,
                "{command:?}: the refreshed view stays in its window"
            );
            let layout = session
                .frame
                .place_selected_layout(session.navigation.window().frame_layout());
            assert_eq!(layout.window, second, "{command:?}");
            // A press in the selected window routes to that window.
            let press = MouseEvent {
                kind: MouseEventKind::Down(crossterm::event::MouseButton::Left),
                column: (layout.rects.body.x + 2) as u16,
                row: (layout.rects.body.y + 1) as u16,
                modifiers: KeyModifiers::NONE,
            };
            assert_eq!(
                layout.route_mouse(press).map(|routed| routed.target),
                Some(window::MouseTarget::Window(second)),
                "{command:?}"
            );
        }
    }

    #[test]
    fn a_narrow_frame_shows_the_selected_window_and_restores_the_pair() {
        let fixture = Fixture::new("narrow");
        let mut session = session(&fixture, 54);
        assert_eq!(
            session.run_window_command(ViewCommand::SplitWindowRight),
            WindowChange::None
        );
        assert_eq!(echo(&session), "Window too narrow to split");
        session.lay_out_windows(ScreenSize {
            width: 100,
            height: 30,
        });
        session.run_window_command(ViewCommand::SplitWindowRight);
        let first = session.frame.selection.selected();
        let second = session.frame.selection.windows().next(first).unwrap();
        let narrow = session.lay_out_windows(ScreenSize {
            width: 54,
            height: 30,
        });
        assert_eq!(narrow.width, 54);
        assert_eq!(session.frame.display.leaves.len(), 1);
        assert!(
            session.frame.selection.windows().contains(second),
            "kept, not deleted"
        );
        // The other window can still be selected; it fills the frame.
        assert_eq!(
            session.run_window_command(ViewCommand::OtherWindow),
            WindowChange::Refit
        );
        assert_eq!(
            session.frame.display.leaves,
            vec![(
                second,
                canvas::Rect {
                    x: 0,
                    y: 0,
                    width: 54,
                    height: 29,
                }
            )]
        );
        let wide = session.lay_out_windows(ScreenSize {
            width: 100,
            height: 30,
        });
        assert_eq!(wide.width, 50);
        assert_eq!(session.frame.display.leaves.len(), 2);
    }

    #[test]
    fn q_on_a_window_s_last_buffer_deletes_the_window_and_only_others() {
        let fixture = Fixture::new("quit");
        let mut session = session(&fixture, 101);
        session.run_window_command(ViewCommand::SplitWindowRight);
        let first = session.frame.selection.selected();
        assert!(!session.navigation.has_kill_replacement());
        assert_eq!(session.quit_window(), WindowChange::Refit);
        assert_eq!(session.frame.selection.windows().len(), 1);
        assert_ne!(session.frame.selection.selected(), first);
        assert_eq!(
            session.navigation.current_path,
            fixture.path("a.org"),
            "still shown"
        );
        session.run_window_command(ViewCommand::SplitWindowRight);
        session.run_window_command(ViewCommand::SplitWindowRight);
        session.run_window_command(ViewCommand::DeleteOtherWindows);
        assert_eq!(session.frame.selection.windows().len(), 1);
        assert_eq!(session.frame.display.requested.width, 101);
    }

    /// A two-window session on a file whose paragraphs wrap, so a change of
    /// window width changes its rows.
    /// Composes the frame as the loop does: the selected window, then the
    /// others.
    fn compose(session: &mut SessionRuntime, width: usize) {
        let layout = session
            .navigation
            .app
            .frame_layout()
            .placed(window::Placement {
                x: 0,
                frame_width: width,
            });
        session.frame.display.presented = layout;
        session.frame.display.canvas.begin_frame(width, 30);
        session
            .navigation
            .app
            .draw_in(&mut session.frame.display.canvas, layout)
            .unwrap();
        session.draw_other_windows(layout).unwrap();
    }

    #[test]
    fn passive_companion_wheel_in_parked_window_preserves_focus_and_origin_points() {
        let fixture = Fixture::new("passive-wheel-parked");
        fs::write(
            fixture.path("a.org"),
            "#+STARTUP: showall\n* Origin\n[[file:b.org][target]]\n",
        )
        .unwrap();
        let width = 210;
        let mut session = session(&fixture, width);
        session.run_window_command(ViewCommand::SplitWindowRight);
        let selected = session.frame.selection.selected();
        let other = session.frame.selection.windows().next(selected).unwrap();
        land_other_window(&mut session);
        {
            let app = parked_app(&mut session, other);
            app.set_point_row(app.link_hits()[0].row);
            app.toggle_link_preview();
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                app.poll_link_preview(false, Duration::ZERO);
                if app.reflow_pending() {
                    app.reflow(app.width, app.height);
                }
                // Loading no longer holds the host interaction. This wheel
                // fixture needs the actual provider before staging its paint.
                app.settle_inspection_for_test();
                if !app.link_preview_waiting() && !app.reflow_pending() {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "parked link preview never settled"
                );
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        let point = parked_app(&mut session, other).source_point().cloned();
        let selected_point = session.navigation.app.source_point().cloned();
        let layout = draw_frame(&mut session, width);
        session.frame.display.presented = layout;
        session.stage_other_entry_rows();
        session
            .frame
            .display
            .presenter
            .present(&mut Vec::new(), &mut session.frame.display.canvas)
            .unwrap();
        session.commit_other_entry_rows();
        let pane = session
            .frame
            .display
            .others
            .iter()
            .find(|layout| layout.window == other)
            .unwrap()
            .link_preview
            .unwrap();
        let body = |session: &SessionRuntime| {
            (pane.y + 1..pane.y + pane.height - 2)
                .map(|row| {
                    session
                        .frame
                        .display
                        .canvas
                        .row_text(row)
                        .chars()
                        .skip(pane.x)
                        .take(pane.width)
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
        };
        let before = body(&session);
        let event = mouse(
            MouseEventKind::ScrollDown,
            (pane.x + 2) as u16,
            (pane.y + 2) as u16,
        );
        for _ in 0..4 {
            assert!(session.auxiliary_input(event).unwrap());
        }
        land_other_window(&mut session);
        draw_frame(&mut session, width);
        assert_ne!(
            body(&session),
            before,
            "wheel must change parked preview rows"
        );
        assert_eq!(session.frame.selection.selected(), selected);
        assert_eq!(
            session.navigation.app.source_point(),
            selected_point.as_ref()
        );
        assert_eq!(
            parked_app(&mut session, other).source_point(),
            point.as_ref()
        );
        // Admit the current companion, then publish a covering frame without
        // staging it. Its owner remains present and must revoke old hit rights.
        session.stage_other_entry_rows();
        session
            .frame
            .display
            .presenter
            .present(&mut Vec::new(), &mut session.frame.display.canvas)
            .unwrap();
        session.commit_other_entry_rows();
        let before_cover = body(&session);
        let (row, column) = before_cover
            .iter()
            .enumerate()
            .find_map(|(row, text)| {
                text.find("Beta paragraph").map(|column| {
                    (
                        pane.y + 1 + row,
                        pane.x + text[..column].chars().count() + 2,
                    )
                })
            })
            .expect("a copied paragraph cell in the companion");
        let serial = session.frame.display.presenter.presented_serial();
        let owner = session
            .navigation
            .parked_runtime(session.reference(other))
            .unwrap()
            .buffer;
        let proves_old_point = |session: &mut SessionRuntime| {
            let mut companion = parked_app(session, other).link_preview.take().unwrap();
            let proved = companion
                .proves_point(
                    &mut session.navigation,
                    owner,
                    ViewCommand::PreviewOpenPoint,
                    row,
                    column,
                    serial,
                )
                .unwrap();
            parked_app(session, other).link_preview = Some(companion);
            proved
        };
        assert!(proves_old_point(&mut session));
        draw_frame(&mut session, width);
        session
            .frame
            .display
            .presenter
            .present(&mut Vec::new(), &mut session.frame.display.canvas)
            .unwrap();
        session.commit_other_entry_rows();
        assert!(!proves_old_point(&mut session));
        session.auxiliary_input(event).unwrap();
        land_other_window(&mut session);
        draw_frame(&mut session, width);
        assert_eq!(
            body(&session),
            before_cover,
            "unstaged companion hits expire"
        );
    }

    #[test]
    fn the_default_minimum_lets_a_phone_split_and_a_pair_fit_in_21_columns() {
        let fixture = Fixture::new("default-minimum");
        let mut session = session_with_minimum(&fixture, 54, window::DEFAULT_MIN_WINDOW_COLUMNS);
        assert_eq!(session.frame.selection.min_columns(), 10);
        session.run_window_command(ViewCommand::SplitWindowRight);
        assert_eq!(
            session.frame.selection.windows().len(),
            2,
            "54 columns split"
        );
        assert_eq!(leaf_widths(&session).len(), 2);
        // 21 columns is two windows of 10 and the divider; 20 shows one.
        session.lay_out_windows(ScreenSize {
            width: 21,
            height: 30,
        });
        assert_eq!(leaf_widths(&session), [10, 10]);
        session.lay_out_windows(ScreenSize {
            width: 20,
            height: 30,
        });
        assert_eq!(leaf_widths(&session), [20], "the pair hides");
        session.lay_out_windows(ScreenSize {
            width: 21,
            height: 30,
        });
        assert_eq!(leaf_widths(&session), [10, 10], "and returns");
        // A frame that cannot hold two windows refuses the split.
        let mut small = session_with_minimum(&fixture, 20, window::DEFAULT_MIN_WINDOW_COLUMNS);
        small.run_window_command(ViewCommand::SplitWindowRight);
        assert_eq!(echo(&small), "Window too narrow to split");
        assert_eq!(small.frame.selection.windows().len(), 1);
    }

    #[test]
    fn a_configured_minimum_governs_split_clamp_and_hide() {
        use crossterm::event::MouseButton::Left;
        let fixture = Fixture::new("configured-minimum");
        let mut tight = session_with_minimum(&fixture, 31, 15);
        tight.run_window_command(ViewCommand::SplitWindowRight);
        assert_eq!(
            tight.frame.selection.windows().len(),
            2,
            "2 * 15 + 1 fits 31"
        );
        let mut refused = session_with_minimum(&fixture, 30, 15);
        refused.lay_out_windows(ScreenSize {
            width: 30,
            height: 30,
        });
        refused.run_window_command(ViewCommand::SplitWindowRight);
        assert_eq!(echo(&refused), "Window too narrow to split");
        let mut session = session_with_minimum(&fixture, 101, 15);
        session.run_window_command(ViewCommand::SplitWindowRight);
        assert_eq!(leaf_widths(&session), [50, 50]);
        session.divider_input(mouse(MouseEventKind::Down(Left), 50, 5));
        session.divider_input(mouse(MouseEventKind::Drag(Left), 99, 9));
        session.apply_divider_drag();
        assert_eq!(leaf_widths(&session), [85, 15]);
        session.divider_input(mouse(MouseEventKind::Drag(Left), 0, 9));
        session.apply_divider_drag();
        assert_eq!(leaf_widths(&session), [15, 85]);
        session.lay_out_windows(ScreenSize {
            width: 30,
            height: 30,
        });
        assert_eq!(
            leaf_widths(&session),
            [30],
            "below 2 * 15 + 1 one window shows"
        );
    }

    #[test]
    fn the_divider_stops_at_the_default_minimum() {
        use crossterm::event::MouseButton::Left;
        let fixture = Fixture::new("drag-default");
        let mut session = session_with_minimum(&fixture, 100, window::DEFAULT_MIN_WINDOW_COLUMNS);
        session.run_window_command(ViewCommand::SplitWindowRight);
        session.divider_input(mouse(MouseEventKind::Down(Left), 49, 5));
        session.divider_input(mouse(MouseEventKind::Drag(Left), 99, 9));
        session.apply_divider_drag();
        assert_eq!(leaf_widths(&session), [89, 10]);
        session.divider_input(mouse(MouseEventKind::Drag(Left), 0, 9));
        session.apply_divider_drag();
        assert_eq!(leaf_widths(&session), [10, 89]);
    }

    #[test]
    fn two_windows_compose_at_the_minimum_and_at_21_columns() {
        use crossterm::event::MouseButton::Left;
        let fixture = Fixture::new("compose-minimum");
        for width in [21usize, 54, 100] {
            let mut session =
                session_with_minimum(&fixture, width, window::DEFAULT_MIN_WINDOW_COLUMNS);
            session.frame.display.canvas = Canvas::new(width, 30);
            session.run_window_command(ViewCommand::SplitWindowRight);
            refit(&mut session);
            land_other_window(&mut session);
            if width > 21 {
                let divider = session.frame.display.dividers[0].x;
                session.divider_input(mouse(MouseEventKind::Down(Left), divider as u16, 5));
                session.divider_input(mouse(MouseEventKind::Drag(Left), 0, 9));
                session.apply_divider_drag();
                assert_eq!(leaf_widths(&session)[0], 10, "dragged to the minimum");
                refit(&mut session);
                land_other_window(&mut session);
            }
            assert_eq!(session.frame.display.leaves.len(), 2, "{width}");
            // The echo area, the header and each modeline truncate in 10
            // columns without underflow, with a message showing too.
            session
                .navigation
                .echo("A long message that cannot fit".to_owned());
            compose(&mut session, width);
            for (id, rect) in session.frame.display.leaves.clone() {
                let canvas = &session.frame.display.canvas;
                let mut scratch = [0u8; 4];
                let text: String = (rect.y..rect.y + rect.height)
                    .flat_map(|y| canvas.row(y)[rect.x..rect.x + rect.width].iter())
                    .filter_map(|cell| canvas.glyph(cell, &mut scratch).map(str::to_owned))
                    .collect();
                assert!(
                    text.contains("Alpha"),
                    "window {id:?} at {width} columns drew no document: {text:?}"
                );
            }
            // The presenter writes the narrow frame without panicking.
            let mut presenter = ScreenPresenter::default();
            presenter
                .present(&mut Vec::new(), &mut session.frame.display.canvas)
                .unwrap();
        }
    }

    #[test]
    fn balance_windows_equalizes_after_a_drag_and_a_resize_and_keeps_places() {
        use crossterm::event::MouseButton::Left;
        let fixture = Fixture::new("balance");
        let (mut session, second) = wrapping_split(&fixture, 121);
        let first = session.frame.selection.selected();
        session.navigation.app.cursor = 7;
        let share = window::TreeShare::new(40, 120).unwrap();
        assert!(session.frame.selection.set_tree_share(second, share));
        session.divider_input(mouse(MouseEventKind::Down(Left), 60, 5));
        session.divider_input(mouse(MouseEventKind::Drag(Left), 80, 9));
        session.divider_input(mouse(MouseEventKind::Up(Left), 80, 9));
        assert_eq!(leaf_widths(&session), [80, 40]);
        session.run_window_command(ViewCommand::BalanceWindows);
        assert_eq!(leaf_widths(&session), [60, 60]);
        assert_eq!(session.frame.selection.selected(), first);
        assert_eq!(session.navigation.app.cursor, 7, "point is kept");
        assert_eq!(session.frame.selection.tree_share(second), None);
        // The balance is a ratio: it holds when the terminal grows.
        session.lay_out_windows(ScreenSize {
            width: 201,
            height: 30,
        });
        assert_eq!(leaf_widths(&session), [100, 100]);
        // After a resize that skewed a dragged pair, it balances again.
        session.divider_input(mouse(MouseEventKind::Down(Left), 100, 5));
        session.divider_input(mouse(MouseEventKind::Up(Left), 150, 9));
        session.lay_out_windows(ScreenSize {
            width: 121,
            height: 30,
        });
        // 150 of 200 columns is 90 of 120, held to 80 by the 40-column minimum.
        assert_eq!(leaf_widths(&session), [80, 40]);
        session.run_window_command(ViewCommand::BalanceWindows);
        assert_eq!(leaf_widths(&session), [60, 60]);
    }

    #[test]
    fn balance_windows_with_one_window_says_so() {
        let fixture = Fixture::new("balance-one");
        let mut session = session(&fixture, 100);
        assert_eq!(
            session.run_window_command(ViewCommand::BalanceWindows),
            WindowChange::None
        );
        assert_eq!(echo(&session), "Only one window; nothing to balance");
        assert_eq!(leaf_widths(&session), [100]);
    }

    fn wrapping_split(fixture: &Fixture, width: usize) -> (SessionRuntime, WindowId) {
        let mut text = String::new();
        for heading in 0..60 {
            text.push_str(&format!("* Heading {heading}\n"));
            for word in 0..60 {
                text.push_str(&format!("word{heading}x{word} "));
            }
            text.push_str("\n\n");
        }
        fs::write(fixture.path("c.org"), text).unwrap();
        let mut session = session(fixture, width);
        show(&mut session, fixture, "c.org");
        session.run_window_command(ViewCommand::SplitWindowRight);
        refit(&mut session);
        let first = session.frame.selection.selected();
        let second = session.frame.selection.windows().next(first).unwrap();
        (session, second)
    }

    #[cfg(not(target_os = "wasi"))]
    #[test]
    fn row_and_column_splits_keep_monitored_idle_with_same_and_different_buffers() {
        if !crate::test_fixtures::run_isolated(
            "tui::frame_state::tests::row_and_column_splits_keep_monitored_idle_with_same_and_different_buffers",
            |_| {},
        ) {
            return;
        }
        for width in [100, 54] {
            for axis in [window::Axis::Rows, window::Axis::Columns] {
                let fixture = Fixture::new("split-doorbell");
                let mut runtime = session_with_minimum(&fixture, width, 10);
                assert!(runtime.split_window(axis));
                refit(&mut runtime);
                if runtime.navigation.staging() {
                    land_stage(&mut runtime);
                }
                land_other_window(&mut runtime);
                crate::tui::key_input::assert_rearmed_wait_for_test();
                let first = runtime.frame.selection.selected();
                let second = runtime.frame.selection.windows().next(first).unwrap();
                assert!(runtime.select_window(second));
                show(&mut runtime, &fixture, "b.org");
                if runtime.navigation.staging() {
                    land_stage(&mut runtime);
                }
                crate::tui::key_input::assert_rearmed_wait_for_test();
                // Three windows must remain equally independent of readiness.
                assert!(runtime.split_window(window::Axis::Rows));
                refit(&mut runtime);
                if runtime.navigation.staging() {
                    land_stage(&mut runtime);
                }
                land_other_window(&mut runtime);
                crate::tui::key_input::assert_rearmed_wait_for_test();
            }
        }
    }

    fn parked_app(session: &mut SessionRuntime, window: WindowId) -> &mut App {
        let reference = window::WindowRef {
            frame: FrameId(0),
            window,
        };
        match session.navigation.parked_view_mut(reference) {
            Some(navigation::Buffer::Document(document)) => &mut document.app,
            _ => panic!("the other window shows a document"),
        }
    }

    /// Poll the other window's reflow the way the event loop does until it
    /// lands.
    fn land_other_window(session: &mut SessionRuntime) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while session.other_window_geometry_pending() {
            assert!(Instant::now() < deadline, "the reflow never landed");
            if !session.poll_other_window_geometry() {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }

    /// The source line of point, and of the window's first row.
    fn place(app: &App) -> (Option<usize>, Option<usize>) {
        (
            app.view.source_lines[app.cursor],
            app.view.source_lines[app.top],
        )
    }

    #[test]
    fn the_other_window_reflows_in_the_background_and_keeps_its_place() {
        let fixture = Fixture::new("parked-fit");
        let (mut session, second) = wrapping_split(&fixture, 161);
        let app = parked_app(&mut session, second);
        let old_width = app.rendered_width;
        let row = app
            .view
            .source_lines
            .iter()
            .position(|line| *line == Some(120))
            .unwrap();
        app.set_point_row(row);
        app.top = row.saturating_sub(3);
        let before = place(app);
        let rows = app.view.row_count();
        session.lay_out_windows(ScreenSize {
            width: 121,
            height: 30,
        });
        let app = parked_app(&mut session, second);
        assert_eq!((app.width, app.height), (60, 30));
        assert_eq!(
            app.rendered_width, old_width,
            "the rows on hand stay until the background reflow lands"
        );
        assert_eq!(app.view.row_count(), rows);
        assert!(session.other_window_geometry_pending(), "the frame waits");
        land_other_window(&mut session);
        let app = parked_app(&mut session, second);
        assert_eq!(app.rendered_width, app.frame_layout().rects.body.width);
        assert!(app.view.row_count() > rows, "narrower rows wrap more");
        assert_eq!(place(app).0, before.0, "point stays on its line");
        assert!(app.cursor >= app.top && app.cursor < app.top + 30);
    }

    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    fn leaf_widths(session: &SessionRuntime) -> Vec<usize> {
        session
            .frame
            .display
            .leaves
            .iter()
            .map(|(_, rect)| rect.width)
            .collect()
    }

    #[test]
    fn dragging_the_divider_resizes_both_windows_and_keeps_their_places() {
        use crossterm::event::MouseButton::Left;
        let fixture = Fixture::new("drag");
        let (mut session, second) = wrapping_split(&fixture, 121);
        let first = session.frame.selection.selected();
        session.frame.display.presented =
            session
                .navigation
                .app
                .frame_layout()
                .placed(window::Placement {
                    x: 0,
                    frame_width: 121,
                });
        let row = |app: &App, line| {
            app.view
                .source_lines
                .iter()
                .position(|source| *source == Some(line))
                .unwrap()
        };
        let point = row(&session.navigation.app, 90);
        session.navigation.app.set_point_row(point);
        let parked = parked_app(&mut session, second);
        let point = row(parked, 150);
        parked.set_point_row(point);
        let (selected_line, parked_line) = (
            place(&session.navigation.app).0,
            place(parked_app(&mut session, second)).0,
        );
        assert_eq!(leaf_widths(&session), [60, 60]);
        assert!(
            !session.divider_input(mouse(MouseEventKind::Down(Left), 59, 5)),
            "a press beside the divider belongs to the window"
        );
        assert!(session.frame.input.divider_drag.is_none());
        assert!(session.divider_input(mouse(MouseEventKind::Down(Left), 60, 5)));
        assert_eq!(session.frame.selection.selected(), first);
        // Motion only records the pointer: the frame lays out once.
        for column in [62, 66, 75] {
            assert!(session.divider_input(mouse(MouseEventKind::Drag(Left), column, 9)));
        }
        assert_eq!(leaf_widths(&session), [60, 60]);
        assert!(session.apply_divider_drag());
        assert_eq!(leaf_widths(&session), [75, 45]);
        assert!(!session.apply_divider_drag(), "nothing new to apply");
        assert_eq!(session.frame.display.requested.width, 75);
        // The divider stops where the right window would go below 40.
        session.divider_input(mouse(MouseEventKind::Drag(Left), 110, 9));
        session.apply_divider_drag();
        assert_eq!(leaf_widths(&session), [80, 40]);
        // The release moves it and ends the drag.
        assert!(session.divider_input(mouse(MouseEventKind::Up(Left), 30, 9)));
        assert!(session.frame.input.divider_drag.is_none());
        assert_eq!(leaf_widths(&session), [40, 80]);
        assert!(
            !session.divider_input(mouse(MouseEventKind::Drag(Left), 70, 9)),
            "motion after the release is not a drag"
        );
        assert_eq!(session.frame.selection.selected(), first);
        refit(&mut session);
        land_other_window(&mut session);
        assert_eq!(session.navigation.app.width, 40);
        assert!(!session.navigation.app.reflow_pending());
        assert_eq!(place(&session.navigation.app).0, selected_line);
        assert_eq!(place(parked_app(&mut session, second)).0, parked_line);
        // The ratio stays in the split tree across a narrow frame and scales
        // with the terminal.
        assert_eq!(
            session
                .lay_out_windows(ScreenSize {
                    width: 54,
                    height: 30
                })
                .width,
            54
        );
        assert_eq!(leaf_widths(&session), [54]);
        session.lay_out_windows(ScreenSize {
            width: 121,
            height: 30,
        });
        assert_eq!(leaf_widths(&session), [40, 80]);
        session.lay_out_windows(ScreenSize {
            width: 241,
            height: 30,
        });
        assert_eq!(leaf_widths(&session), [80, 160]);
    }

    /// What a divider drag costs: opens `OV_DRAG_FILE` in two side-by-side
    /// windows at `OV_DRAG_COLS` (default 210) by 50 rows, then drags the
    /// divider `OV_DRAG_STEPS` columns (default 30), one layout per step as
    /// one drawn frame each would, and reports the UI-thread time of each
    /// step and how long both windows' rows take to land after the last.
    /// `OV_DRAG_FILE=FILE cargo test --release divider_drag_harness --
    /// --ignored --nocapture`.
    #[test]
    #[ignore = "manual divider drag benchmark"]
    fn divider_drag_harness() {
        use crossterm::event::MouseButton::Left;
        let path = std::env::var_os("OV_DRAG_FILE").expect("OV_DRAG_FILE names a file");
        let number = |name: &str, default: usize| {
            std::env::var(name)
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(default)
        };
        let (width, steps) = (number("OV_DRAG_COLS", 210), number("OV_DRAG_STEPS", 30));
        let path = PathBuf::from(path).canonicalize().unwrap();
        let fixture = Fixture::new("drag-harness");
        let mut session = session(&fixture, width);
        let size = ScreenSize { width, height: 50 };
        session.frame.display.surface = size;
        // A harness input, not a mode decision: `.org` files open as Org,
        // every other file in a source view.
        let source = path.extension().is_none_or(|extension| extension != "org");
        let next = if source {
            let link = FileLink {
                path: path.clone(),
                revision: None,
                line: None,
                search: None,
                column: None,
            };
            navigation::Buffer::Source(Box::new(SourceView::open(&link, width, 50).unwrap()))
        } else {
            let raw = fs::read_to_string(&path).unwrap();
            let document = OutlineDocument::from_source(&crate::mode::ORG_MODE, &raw, &path);
            let app = App::from_document(&document, &path, width, 50);
            navigation::Buffer::Document(Box::new(navigation::DocumentBuffer::new(app, document)))
        };
        session
            .navigation
            .switch_buffer((path.clone(), None), next, navigation::Leave::BACK);
        session.lay_out_windows(size);
        session.run_window_command(ViewCommand::SplitWindowRight);
        let settle = |session: &mut SessionRuntime| {
            let started = Instant::now();
            loop {
                let requested = session.frame.display.requested;
                fit_active_view(
                    requested,
                    &mut session.navigation.app,
                    session.navigation.source_view.as_mut(),
                    &mut session.navigation.stage_rx,
                );
                preparation::advance_stage(
                    &mut session.navigation.stage_rx,
                    &mut session.navigation.app,
                );
                session.poll_other_window_geometry();
                let selected = session
                    .navigation
                    .source_view
                    .as_ref()
                    .map_or(session.navigation.app.reflow_pending(), |view| {
                        buffer::StyledRows::geometry_pending(view)
                    });
                if !selected && !session.other_window_geometry_pending() {
                    return started.elapsed();
                }
                std::thread::sleep(Duration::from_micros(200));
            }
        };
        settle(&mut session);
        let layout = session.navigation.source_view.as_ref().map_or_else(
            || session.navigation.app.frame_layout(),
            SourceView::frame_layout,
        );
        session.frame.display.presented = layout.placed(window::Placement {
            x: 0,
            frame_width: width,
        });
        let start = session.frame.display.dividers[0].x;
        assert!(session.divider_input(mouse(MouseEventKind::Down(Left), start as u16, 5)));
        let mut times = Vec::with_capacity(steps);
        let mut layouts = 0;
        for step in 1..=steps {
            let started = Instant::now();
            session.divider_input(mouse(MouseEventKind::Drag(Left), (start + step) as u16, 5));
            layouts += usize::from(session.apply_divider_drag());
            let requested = session.frame.display.requested;
            fit_active_view(
                requested,
                &mut session.navigation.app,
                session.navigation.source_view.as_mut(),
                &mut session.navigation.stage_rx,
            );
            preparation::advance_stage(
                &mut session.navigation.stage_rx,
                &mut session.navigation.app,
            );
            session.poll_other_window_geometry();
            times.push(started.elapsed());
        }
        session.divider_input(mouse(MouseEventKind::Up(Left), (start + steps) as u16, 5));
        let landed = settle(&mut session);
        times.sort();
        eprintln!(
            "file={} cols={width} steps={steps} layouts={layouts} widths={:?} step_ui p50={:?} max={:?} rows_landed_after={landed:?}",
            path.display(),
            leaf_widths(&session),
            times[times.len() / 2],
            times[times.len() - 1],
        );
    }

    #[test]
    fn idle_window_polls_and_pointer_motion_do_not_allocate() {
        use crossterm::event::MouseButton::Left;
        let fixture = Fixture::new("drag-alloc");
        let (mut session, _) = wrapping_split(&fixture, 121);
        session.frame.display.presented =
            session
                .navigation
                .app
                .frame_layout()
                .placed(window::Placement {
                    x: 0,
                    frame_width: 121,
                });
        land_other_window(&mut session);
        let warm = |session: &mut SessionRuntime| {
            std::hint::black_box(session.other_window_geometry_pending());
            std::hint::black_box(session.poll_other_window_geometry());
            // Motion over a window, over the divider and back, and a press
            // and drag that are not on the divider.
            for (kind, column) in [
                (MouseEventKind::Moved, 20),
                (MouseEventKind::Moved, 60),
                (MouseEventKind::Moved, 60),
                (MouseEventKind::Moved, 90),
                (MouseEventKind::Down(Left), 20),
                (MouseEventKind::Drag(Left), 25),
                (MouseEventKind::Up(Left), 25),
            ] {
                std::hint::black_box(session.divider_input(mouse(kind, column, 5)));
            }
        };
        warm(&mut session);
        let (_, allocations) = crate::alloc_count::count_allocations(|| warm(&mut session));
        assert_eq!(allocations, 0);
    }

    /// The tree companion's width beside the selected window's contents.
    fn tree_width(session: &SessionRuntime) -> Option<usize> {
        session
            .navigation
            .app
            .frame_layout()
            .companion
            .map(|tree| tree.total.width)
    }

    #[test]
    fn dragging_a_tree_border_keeps_its_width_per_window() {
        use crossterm::event::MouseButton::Left;
        let fixture = Fixture::new("tree-drag");
        let (mut session, second) = wrapping_split(&fixture, 241);
        let first = session.frame.selection.selected();
        window::focus_companion(&mut session.navigation.app, true, false);
        let parked = parked_app(&mut session, second);
        window::focus_companion(parked, true, false);
        refit(&mut session);
        let present = |session: &mut SessionRuntime| {
            session.frame.display.presented =
                session
                    .navigation
                    .app
                    .frame_layout()
                    .placed(window::Placement {
                        x: 0,
                        frame_width: session.frame.display.surface.width,
                    });
        };
        present(&mut session);
        assert_eq!(leaf_widths(&session), [120, 120]);
        assert_eq!(tree_width(&session), Some(36), "30 percent by default");
        // The press lands on the tree's divider, not the window's.
        assert!(session.divider_input(mouse(MouseEventKind::Down(Left), 36, 5)));
        assert_eq!(
            session.frame.input.divider_drag.map(|drag| drag.line),
            Some(window::MouseTarget::CompanionLine(first))
        );
        session.divider_input(mouse(MouseEventKind::Drag(Left), 50, 5));
        assert!(session.apply_divider_drag());
        assert_eq!(tree_width(&session), Some(50));
        // The contents wait for rows at their new width as a ghost: their
        // old rows in their own faces, drawn as without a ghost.
        refit(&mut session);
        let layout = session
            .navigation
            .app
            .frame_layout()
            .placed(window::Placement {
                x: 0,
                frame_width: 241,
            });
        let compose = |session: &mut SessionRuntime, ghost: bool| {
            session.frame.display.canvas = Canvas::new(241, 30);
            session.frame.display.ghost = ghost;
            session
                .navigation
                .app
                .draw_in(&mut session.frame.display.canvas, layout)
                .unwrap();
            session.draw_other_windows(layout).unwrap();
            let canvas = &session.frame.display.canvas;
            (0..30)
                .map(|y| {
                    let colours: Vec<_> = canvas
                        .row(y)
                        .iter()
                        .map(|cell| {
                            (
                                canvas.palette.rgb_of(cell.fg),
                                canvas.palette.rgb_of(cell.bg),
                            )
                        })
                        .collect();
                    (canvas.row_text(y), colours)
                })
                .collect::<Vec<_>>()
        };
        let ghost = compose(&mut session, true);
        assert!(!ghost[layout.rects.body.y].0.trim().is_empty());
        assert_eq!(ghost, compose(&mut session, false));
        session.frame.display.ghost = false;
        session.frame.display.presented = layout;
        assert_eq!(leaf_widths(&session), [120, 120], "only the tree moved");
        // The tree keeps 28 columns and the contents 40.
        session.divider_input(mouse(MouseEventKind::Drag(Left), 110, 5));
        session.apply_divider_drag();
        assert_eq!(tree_width(&session), Some(79));
        session.divider_input(mouse(MouseEventKind::Drag(Left), 3, 5));
        session.apply_divider_drag();
        assert_eq!(tree_width(&session), Some(28));
        session.divider_input(mouse(MouseEventKind::Up(Left), 60, 5));
        assert_eq!(tree_width(&session), Some(60));
        assert_eq!(session.frame.selection.selected(), first);
        // The width is the window's: hidden and summoned again, and after a
        // terminal resize, the tree keeps its share; the other window keeps
        // the default.
        let tree = session.navigation.app.tree_cache.as_mut().unwrap();
        tree.state.shown = false;
        assert_eq!(tree_width(&session), None);
        session
            .navigation
            .app
            .tree_cache
            .as_mut()
            .unwrap()
            .state
            .shown = true;
        assert_eq!(tree_width(&session), Some(60));
        session.lay_out_windows(ScreenSize {
            width: 361,
            height: 30,
        });
        refit(&mut session);
        assert_eq!(leaf_widths(&session), [180, 180]);
        assert_eq!(tree_width(&session), Some(90));
        let parked = parked_app(&mut session, second);
        assert_eq!(parked.tree_share, None);
        assert_eq!(parked.frame_layout().companion.unwrap().total.width, 48);
        // A view newly shown in the window takes the window's width.
        show(&mut session, &fixture, "b.org");
        window::focus_companion(&mut session.navigation.app, true, false);
        session.apply_tree_share();
        assert_eq!(tree_width(&session), Some(90));
        // The other window's share reaches its view on the next layout.
        let share = window::TreeShare::new(40, 120).unwrap();
        assert!(session.frame.selection.set_tree_share(second, share));
        session.lay_out_windows(ScreenSize {
            width: 241,
            height: 30,
        });
        let parked = parked_app(&mut session, second);
        assert_eq!(parked.tree_share, Some(share));
        assert_eq!(parked.frame_layout().companion.unwrap().total.width, 40);
    }

    #[test]
    fn a_drag_shows_waiting_windows_as_ghosts_until_their_rows_land() {
        use crossterm::event::MouseButton::Left;
        let fixture = Fixture::new("drag-ghost");
        let (mut session, _) = wrapping_split(&fixture, 121);
        let layout_of = |session: &SessionRuntime| {
            session
                .navigation
                .app
                .frame_layout()
                .placed(window::Placement {
                    x: 0,
                    frame_width: 121,
                })
        };
        session.frame.display.presented = layout_of(&session);
        session.frame.display.canvas = Canvas::new(121, 30);
        // Compose a frame as the loop does.
        let draw = |session: &mut SessionRuntime| {
            let layout = layout_of(session);
            session.frame.display.canvas.begin_frame(121, 30);
            session
                .navigation
                .app
                .draw_in(&mut session.frame.display.canvas, layout)
                .unwrap();
            session.draw_other_windows(layout).unwrap();
        };
        // Each window's body as composed: per row its glyphs and their
        // colours, from the body's own first column.
        type Body = Vec<Vec<(char, Option<[u8; 3]>, Option<[u8; 3]>)>>;
        let bodies = |session: &SessionRuntime| -> [Body; 2] {
            let canvas = &session.frame.display.canvas;
            [
                layout_of(session).rects.body,
                session.frame.display.others[0].rects.body,
            ]
            .map(|body| {
                (body.y..body.y + body.height)
                    .map(|y| {
                        let text: Vec<char> = canvas.row_text(y).chars().collect();
                        (body.x..body.x + body.width)
                            .map(|x| {
                                let cell = canvas.row(y)[x];
                                (
                                    text.get(x).copied().unwrap_or(' '),
                                    canvas.palette.rgb_of(cell.fg),
                                    canvas.palette.rgb_of(cell.bg),
                                )
                            })
                            .collect()
                    })
                    .collect()
            })
        };
        // Present the composed frame; the rows the presenter wrote.
        let mut presenter = ScreenPresenter::default();
        let mut present = |session: &mut SessionRuntime| {
            presenter
                .present(&mut Vec::new(), &mut session.frame.display.canvas)
                .unwrap();
            presenter.last_written().rows
        };
        // The modeline row as composed: its text and each cell's background.
        let modelines = |session: &SessionRuntime| {
            let canvas = &session.frame.display.canvas;
            let y = layout_of(session).rects.modeline.y;
            (
                canvas.row_text(y),
                (0..121)
                    .map(|x| canvas.palette.rgb_of(canvas.row(y)[x].bg))
                    .collect::<Vec<_>>(),
            )
        };
        assert!(!session.ghosting());
        draw(&mut session);
        let before = bodies(&session);
        let before_modelines = modelines(&session);
        present(&mut session);
        draw(&mut session);
        assert_eq!(
            present(&mut session),
            0,
            "an unchanged frame writes nothing"
        );
        session.divider_input(mouse(MouseEventKind::Down(Left), 60, 5));
        session.divider_input(mouse(MouseEventKind::Drag(Left), 70, 5));
        assert!(session.apply_divider_drag());
        // The loop then fits the selected view, which starts its stage.
        let requested = session.frame.display.requested;
        fit_active_view(
            requested,
            &mut session.navigation.app,
            None,
            &mut session.navigation.stage_rx,
        );
        // Both windows wait for rows at their new widths: the frame is not
        // held, and each shows its old rows in their own faces, clipped to
        // its new width or with blank columns, and they reach the terminal.
        assert!(session.ghosting());
        draw(&mut session);
        let ghost = bodies(&session);
        // The modelines do not wait for the rows: a ghost frame draws each
        // at its window's new width, as after the rows land (C399).
        let ghost_modelines = modelines(&session);
        assert_ne!(ghost_modelines, before_modelines);
        let divider = session.frame.display.dividers[0].x;
        assert_eq!(ghost_modelines.0.chars().nth(divider), Some('│'));
        assert!(
            ghost_modelines.1.iter().enumerate().all(|(column, bg)| {
                if column == divider {
                    *bg == faces::VERTICAL_BORDER.bg
                } else {
                    bg.is_some()
                }
            }),
            "the vertical divider separates the modeline bands: {:?}",
            ghost_modelines.0
        );
        for (window, (old, new)) in before.iter().zip(&ghost).enumerate() {
            assert_ne!(old[0].len(), new[0].len(), "window {window} changed width");
            for (y, (old, new)) in old.iter().zip(new).enumerate() {
                // The last column is the body's blank margin.
                for (x, cell) in new[..new.len() - 1].iter().enumerate() {
                    let expected = old
                        .get(x)
                        .filter(|_| x + 1 < old.len())
                        .copied()
                        .unwrap_or((' ', None, None));
                    assert_eq!(*cell, expected, "window {window}, row {y}, column {x}");
                }
            }
        }
        let body_rows = layout_of(&session).rects.body.height;
        assert!(
            present(&mut session) >= body_rows,
            "the ghost rows are written"
        );
        let (_, allocations) = crate::alloc_count::count_allocations(|| draw(&mut session));
        assert_eq!(allocations, 0, "a ghost frame allocates nothing");
        let deadline = Instant::now() + Duration::from_secs(30);
        while session.navigation.app.reflow_pending() {
            assert!(
                Instant::now() < deadline,
                "the selected reflow never landed"
            );
            preparation::advance_stage(
                &mut session.navigation.stage_rx,
                &mut session.navigation.app,
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        land_other_window(&mut session);
        session.divider_input(mouse(MouseEventKind::Up(Left), 70, 5));
        assert!(!session.ghosting(), "the ghost ends when the rows land");
        draw(&mut session);
        assert_eq!(modelines(&session), ghost_modelines);
        // The real rows replace the old ones: the wider left window fills
        // columns its old rows never reached, in the same faces.
        let landed = bodies(&session);
        let old_width = before[0][0].len();
        assert!(landed[0]
            .iter()
            .any(|row| row[old_width..].iter().any(|cell| cell.0 != ' ')));
        assert_eq!(landed[0][0][0].1, before[0][0][0].1, "the same faces");
        assert!(present(&mut session) >= body_rows);
    }

    #[test]
    fn a_press_on_the_divider_runs_whatever_its_binding_names() {
        use crossterm::event::MouseButton::{Left, Right};
        let fixture = Fixture::new("drag-binding");
        let (mut session, _) = wrapping_split(&fixture, 121);
        session.frame.display.presented =
            session
                .navigation
                .app
                .frame_layout()
                .placed(window::Placement {
                    x: 0,
                    frame_width: 121,
                });
        assert!(
            !session.divider_input(mouse(MouseEventKind::Down(Right), 60, 5)),
            "an unbound press goes on as usual"
        );
        assert!(session.frame.input.deferred_command.is_none());
        session
            .frame
            .input
            .keymap
            .bind_kbd("<vertical-line> <down-mouse-1>", ViewCommand::OtherWindow)
            .unwrap();
        assert!(session.divider_input(mouse(MouseEventKind::Down(Left), 60, 5)));
        assert!(session.frame.input.divider_drag.is_none());
        assert_eq!(
            session.frame.input.deferred_command,
            Some(ViewCommand::OtherWindow)
        );
        assert!(matches!(
            session.frame.input.deferred_event,
            Some(InputEvent {
                event: Event::Key(KeyEvent {
                    code: KeyCode::Null,
                    ..
                }),
                stamp: None,
                ..
            })
        ));
    }

    #[test]
    fn the_divider_is_highlighted_while_hovered_and_dragged() {
        use crossterm::event::MouseButton::Left;
        let fixture = Fixture::new("drag-face");
        let (mut session, _) = wrapping_split(&fixture, 121);
        let layout = session
            .navigation
            .app
            .frame_layout()
            .placed(window::Placement {
                x: 0,
                frame_width: 121,
            });
        session.frame.display.presented = layout;
        session.frame.display.canvas = Canvas::new(121, 30);
        let divider = |session: &mut SessionRuntime, x| {
            session.frame.display.canvas.begin_frame(121, 30);
            session.draw_other_windows(layout).unwrap();
            let canvas = &session.frame.display.canvas;
            assert_eq!(canvas.row_text(5).chars().nth(x), Some('│'));
            canvas.palette.rgb_of(canvas.row(5)[x].fg)
        };
        let plain = divider(&mut session, 60);
        session.frame.display.redraw = false;
        assert!(session.divider_input(mouse(MouseEventKind::Moved, 60, 5)));
        assert!(session.frame.display.redraw);
        let hot = divider(&mut session, 60);
        assert_ne!(hot, plain);
        assert!(!session.divider_input(mouse(MouseEventKind::Moved, 20, 5)));
        assert_eq!(divider(&mut session, 60), plain, "the pointer left it");
        session.divider_input(mouse(MouseEventKind::Down(Left), 60, 5));
        session.divider_input(mouse(MouseEventKind::Drag(Left), 70, 5));
        session.apply_divider_drag();
        assert!(session.ghosting());
        assert_eq!(
            divider(&mut session, 70),
            hot,
            "highlighted while the other window waits for its rows"
        );
        land_other_window(&mut session);
        session.frame.display.ghost = false;
        assert_eq!(divider(&mut session, 70), hot, "and once they land");
        session.divider_input(mouse(MouseEventKind::Up(Left), 70, 5));
        assert_eq!(divider(&mut session, 70), plain);
    }

    #[test]
    fn the_divider_does_not_drag_while_a_prompt_or_picker_is_open() {
        use crossterm::event::MouseButton::Left;
        let fixture = Fixture::new("drag-menu");
        let (mut session, _) = wrapping_split(&fixture, 121);
        session.frame.display.presented =
            session
                .navigation
                .app
                .frame_layout()
                .placed(window::Placement {
                    x: 0,
                    frame_width: 121,
                });
        session.frame.input.overlay = Overlay::Confirm(Confirmation::new(
            ConfirmAction::OpenUrl("https://example.com".into()),
            Instant::now(),
        ));
        // The confirmation window covers the divider and takes the press.
        assert!(!session.divider_input(mouse(MouseEventKind::Down(Left), 60, 5)));
        assert!(session.frame.input.divider_drag.is_none());
        assert!(!session.divider_input(mouse(MouseEventKind::Moved, 60, 5)));
        assert!(session.frame.input.divider_hover.is_none());
        // A drag under way ends when the confirmation window opens.
        session.frame.input.overlay = Overlay::None;
        session.divider_input(mouse(MouseEventKind::Down(Left), 60, 5));
        assert!(session.frame.input.divider_drag.is_some());
        session.frame.input.overlay = Overlay::Confirm(Confirmation::new(
            ConfirmAction::OpenUrl("https://example.com".into()),
            Instant::now(),
        ));
        assert!(!session.divider_input(mouse(MouseEventKind::Down(Left), 60, 5)));
        assert!(session.frame.input.divider_drag.is_none());
        session.divider_input(mouse(MouseEventKind::Drag(Left), 75, 5));
        assert!(!session.apply_divider_drag());
        assert_eq!(leaf_widths(&session), [60, 60]);
        // A picker opened during a drag ends it; the layout stays.
        session.frame.input.overlay = Overlay::None;
        session.divider_input(mouse(MouseEventKind::Down(Left), 60, 5));
        session.divider_input(mouse(MouseEventKind::Drag(Left), 65, 5));
        session.frame.input.overlay = Overlay::CommandPalette(CommandPalette::new(
            &session.frame.input.keymap,
            &crate::mode::ORG_MODE,
        ));
        assert!(!session.apply_divider_drag());
        assert!(session.frame.input.divider_drag.is_none());
        assert!(!session.divider_input(mouse(MouseEventKind::Drag(Left), 90, 5)));
        assert!(!session.apply_divider_drag());
        assert_eq!(leaf_widths(&session), [60, 60]);
        // From M-x there is no divider to drag.
        session.frame.input.overlay = Overlay::None;
        assert_eq!(
            session.run_window_command(ViewCommand::MouseDragVerticalLine),
            WindowChange::None
        );
        assert_eq!(
            echo(&session),
            "Drag the divider between two windows with the mouse"
        );
        // Maps left active by the closed picker do not shadow the press.
        session
            .frame
            .input
            .keymap
            .set_modes(&crate::mode::ORG_MODE, &[KeyMode::Minibuffer], &[]);
        assert!(session.divider_input(mouse(MouseEventKind::Down(Left), 60, 5)));
        assert!(session.frame.input.divider_drag.is_some());
    }

    #[test]
    fn a_click_in_the_right_window_lands_through_its_presented_cells() {
        let fixture = Fixture::new("click");
        let mut session = session(&fixture, 101);
        session.run_window_command(ViewCommand::SplitWindowRight);
        session.run_window_command(ViewCommand::OtherWindow);
        refit(&mut session);
        let layout = session
            .navigation
            .app
            .frame_layout()
            .placed(window::Placement {
                x: session.selected_column(),
                frame_width: 101,
            });
        assert_eq!(layout.rects.total.x, 51);
        session.frame.display.canvas = Canvas::new(101, 30);
        session.frame.display.canvas.begin_frame(101, 30);
        session.frame.display.canvas.positions.buffer = session
            .navigation
            .displayed_identity
            .as_ref()
            .and_then(|identity| identity.runtime())
            .map(|runtime| runtime.buffer);
        session
            .navigation
            .app
            .draw_in(&mut session.frame.display.canvas, layout)
            .unwrap();
        session
            .frame
            .display
            .presenter
            .present(&mut Vec::new(), &mut session.frame.display.canvas)
            .unwrap();
        session.frame.display.presented = layout;
        // Routed input is window-local: column 3 of the body's third row.
        let row = layout.rects.body.y - layout.rects.total.y + 2;
        assert!(
            crate::tui::cursor_dispatch::pointer_point(&session, row, 3).is_some(),
            "a window-local click maps through frame-wide cells"
        );
    }

    #[test]
    fn an_open_menu_or_prompt_keeps_its_origin_window_selected() {
        let fixture = Fixture::new("origin");
        let mut session = session(&fixture, 101);
        session.run_window_command(ViewCommand::SplitWindowRight);
        let origin = session.frame.selection.selected();
        let layout = session
            .navigation
            .app
            .frame_layout()
            .placed(window::Placement {
                x: 0,
                frame_width: 101,
            });
        session.frame.display.canvas = Canvas::new(101, 30);
        session.draw_other_windows(layout).unwrap();
        let press = MouseEvent {
            kind: MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: 70,
            row: 5,
            modifiers: KeyModifiers::NONE,
        };
        assert!(session.presses_other_window(press));
        session.frame.input.overlay = Overlay::Confirm(Confirmation::new(
            ConfirmAction::OpenUrl("https://example.com".into()),
            Instant::now(),
        ));
        assert!(matches!(
            session.other_window_input(press),
            OtherWindowInput::Consumed
        ));
        assert_eq!(session.frame.selection.selected(), origin);
        // Picker and search maps shadow the window keys, so a picker started
        // in one window cannot move focus before it accepts or cancels there.
        let mut keymap = Keymap::document_defaults();
        for mode in [
            KeyMode::FindFile,
            KeyMode::BufferSearch,
            KeyMode::MarkSearch,
            KeyMode::CommandPalette,
            KeyMode::Xref,
            KeyMode::Isearch,
        ] {
            keymap.set_modes(&crate::mode::ORG_MODE, &[KeyMode::Minibuffer, mode], &[]);
            for key in ['x', 'o'] {
                let event = KeyEvent::new(KeyCode::Char(key), KeyModifiers::CONTROL);
                assert!(
                    !matches!(keymap.feed(event), KeyResolution::Command(c) if c.is_window_command()),
                    "{mode:?}"
                );
            }
            keymap.cancel();
        }
        // Without a menu the press selects the window and replays there.
        session.frame.input.overlay = Overlay::None;
        assert!(matches!(
            session.other_window_input(press),
            OtherWindowInput::Selected
        ));
        assert_ne!(session.frame.selection.selected(), origin);
        assert!(session.frame.input.replay_after_present.is_some());
    }

    #[test]
    fn the_wheel_scrolls_the_other_window_without_selecting_it() {
        let fixture = Fixture::new("wheel");
        let mut session = session(&fixture, 101);
        session.run_window_command(ViewCommand::SplitWindowRight);
        let origin = session.frame.selection.selected();
        let other = session.frame.selection.windows().next(origin).unwrap();
        let layout = session
            .navigation
            .app
            .frame_layout()
            .placed(window::Placement {
                x: 0,
                frame_width: 101,
            });
        session.frame.display.canvas = Canvas::new(101, 30);
        session.draw_other_windows(layout).unwrap();
        let top = |session: &mut SessionRuntime| {
            session
                .navigation
                .parked_view_mut(session.reference(other))
                .unwrap()
                .companion_view()
                .window_rows()
                .top
        };
        let before = top(&mut session);
        let wheel = MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 70,
            row: 5,
            modifiers: KeyModifiers::NONE,
        };
        for _ in 0..3 {
            assert!(matches!(
                session.other_window_input(wheel),
                OtherWindowInput::Consumed
            ));
        }
        assert!(top(&mut session) > before);
        assert_eq!(session.frame.selection.selected(), origin);
        assert_eq!(
            session.navigation.app.top, 0,
            "the selected window stays put"
        );
    }

    #[test]
    fn a_wheel_burst_crossing_windows_scrolls_each_by_its_own_ticks() {
        // C675: ticks over the other window ramped the selected window's next
        // burst, so a burst crossing the border over-scrolled one window.
        const TICKS: usize = 5;
        for command in [ViewCommand::SplitWindowRight, ViewCommand::SplitWindowBelow] {
            let split = || {
                let fixture = Fixture::new("wheel-crossing");
                let mut session = session(&fixture, 101);
                assert_eq!(session.run_window_command(command), WindowChange::Refit);
                refit(&mut session);
                let layout = session
                    .frame
                    .place_selected_layout(session.navigation.window().frame_layout());
                session.frame.display.canvas = Canvas::new(101, 30);
                session.draw_other_windows(layout).unwrap();
                session.frame.display.presented = layout;
                session
            };
            // Ticks over the other window, one event at a time as its input
            // arrives; returns how far that window scrolled.
            let other_ticks = |session: &mut SessionRuntime| {
                let other = session.frame.display.others[0];
                let reference = session.reference(other.window);
                let top = |session: &mut SessionRuntime| {
                    session
                        .navigation
                        .parked_view_mut(reference)
                        .unwrap()
                        .companion_view()
                        .window_rows()
                        .top
                };
                let before = top(session);
                let wheel = MouseEvent {
                    kind: MouseEventKind::ScrollDown,
                    column: (other.rects.body.x + 2) as u16,
                    row: (other.rects.body.y + 1) as u16,
                    modifiers: KeyModifiers::NONE,
                };
                for _ in 0..TICKS {
                    assert!(matches!(
                        session.other_window_input(wheel),
                        OtherWindowInput::Consumed
                    ));
                }
                top(session) - before
            };
            // One coalesced burst over the selected window.
            let selected_burst = |session: &mut SessionRuntime| {
                let target = window::MouseTarget::Window(session.frame.selection.selected());
                session.frame.input.wheel_amount(
                    Some(target),
                    &mut session.navigation.pace,
                    1,
                    TICKS,
                    Instant::now(),
                )
            };
            let selected_alone = selected_burst(&mut split());
            let other_alone = other_ticks(&mut split());
            assert!(selected_alone > 0 && other_alone > 0, "{command:?}");

            let mut session = split();
            assert_eq!(other_ticks(&mut session), other_alone, "{command:?}");
            assert_eq!(
                selected_burst(&mut session),
                selected_alone,
                "{command:?}: the other window's ticks do not ramp this burst"
            );
            let mut session = split();
            assert_eq!(selected_burst(&mut session), selected_alone, "{command:?}");
            assert_eq!(
                other_ticks(&mut session),
                other_alone,
                "{command:?}: this burst does not ramp the other window"
            );
            // Moving the wheel between targets stays allocation-free.
            let (_, allocations) =
                crate::alloc_count::count_allocations(|| selected_burst(&mut session));
            assert_eq!(allocations, 0, "{command:?}: warm wheel target change");
        }
    }

    #[test]
    fn queued_observed_keys_keep_individual_permits_while_cursor_waits() {
        let fixture = Fixture::new("queued-cursor-admission");
        let mut runtime = session(&fixture, 54);
        runtime
            .frame
            .input
            .cursor_publication
            .fresh_input(super::super::interaction_input::CursorPublication::controller());
        runtime.frame.input.cursor_publication.activate();
        for _ in 0..2 {
            let mut event = InputEvent::observed(
                Event::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
                interaction_statistics::Kind::Key,
                Instant::now(),
            );
            runtime.frame.input.admit_input(&mut event);
            let raw = runtime
                .frame
                .input
                .interaction_timing
                .enter(event, Instant::now());
            let queued = runtime.frame.input.retain_input(raw);
            assert!(runtime.frame.input.current_cursor_publication.is_none());
            runtime.frame.input.typeahead.push_back(queued);
        }
        assert!(matches!(
            runtime.frame.input.cursor_publication,
            super::super::frame_present::CursorPublicationState::Admitted(_)
        ));
        while let Some(mut event) = runtime.frame.input.typeahead.pop_front() {
            runtime.frame.input.admit_input(&mut event);
            assert!(runtime
                .frame
                .input
                .current_cursor_publication
                .take()
                .is_some());
        }
        let mut replay =
            InputEvent::synthetic(Event::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)));
        runtime.frame.input.admit_input(&mut replay);
        assert!(runtime.frame.input.current_cursor_publication.is_none());
    }

    #[test]
    fn cancelling_pending_cursor_keeps_proved_point_and_discards_queued_motion() {
        let fixture = Fixture::new("cancel-cursor-continuation");
        let mut runtime = rust_session(&fixture, 54);
        present_cursor_frame(&mut runtime, 54);
        for _ in 0..60 {
            runtime
                .frame
                .input
                .cursor_publication
                .fresh_input(super::super::interaction_input::CursorPublication::controller());
            run_cursor_fixture(&mut runtime, ViewCommand::LineDown, None);
            if runtime.frame.input.pending_cursor.is_some() {
                break;
            }
            present_cursor_frame(&mut runtime, 54);
        }
        assert!(runtime.frame.input.pending_cursor.is_some());
        let point = cursor_hit(&runtime);
        runtime
            .frame
            .input
            .typeahead
            .push_back(InputEvent::synthetic(Event::Key(KeyEvent::new(
                KeyCode::Down,
                KeyModifiers::NONE,
            ))));
        assert!(cursor_dispatch::cancel_pending(&mut runtime));
        assert!(runtime.frame.input.pending_cursor.is_none());
        assert!(runtime.frame.input.typeahead.is_empty());
        assert_eq!(cursor_hit(&runtime), point);
        assert!(!cursor_dispatch::cancel_pending(&mut runtime));
        assert!(matches!(
            runtime.frame.input.cursor_publication,
            super::super::frame_present::CursorPublicationState::None
        ));
    }

    #[test]
    fn viewport_edge_cursor_continuation_is_composed_before_one_terminal_update() {
        use crate::tui::motion::CursorWindow;
        #[derive(Default)]
        struct Output {
            writes: usize,
            flushes: usize,
        }
        impl io::Write for Output {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.writes += 1;
                Ok(bytes.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                self.flushes += 1;
                Ok(())
            }
        }
        let fixture = Fixture::new("private-cursor-continuation");
        for width in [100, 54] {
            for (mode, wrapped) in [
                (&crate::mode::RUST_MODE, true),
                (&crate::mode::RUST_MODE, false),
                (&crate::mode::ORG_MODE, true),
                (&crate::mode::MARKDOWN_MODE, true),
            ] {
                let mut runtime = if mode == &crate::mode::RUST_MODE {
                    use super::super::line_wrap::{Defaults, LineWrapOwner, Style};
                    let path = fixture.path("long-cursor-lines.rs");
                    let source = (0..120)
                        .map(|row| {
                            format!("    // ROW_{row:03} {}\n", "long source words ".repeat(14))
                        })
                        .collect::<String>();
                    fs::write(&path, source).unwrap();
                    let mut runtime = rust_session_from_path(&fixture, width, path);
                    let view = runtime.navigation.source_view.as_mut().unwrap();
                    view.configure_line_wrap(Defaults {
                        style: if wrapped { Style::Indented } else { Style::Off },
                    });
                    view.wait_until("wrapped cursor geometry", SourceView::first_viewport_ready);
                    runtime
                } else {
                    let mut runtime = session(&fixture, width);
                    let path = fixture.path("cursor-content");
                    let source = (0..120)
                        .map(|line| format!("ROW_{line:03} body\n\n"))
                        .collect::<String>();
                    let prepared = OutlineDocument::from_source(mode, &source, &path);
                    let app = App::from_document(&prepared, &path, width, 30);
                    runtime.navigation.switch_buffer(
                        (path, None),
                        navigation::Buffer::Document(Box::new(navigation::DocumentBuffer::new(
                            app, prepared,
                        ))),
                        navigation::Leave::BACK,
                    );
                    runtime
                };
                present_cursor_frame(&mut runtime, width);
                for _ in 0..60 {
                    runtime.frame.input.cursor_publication.fresh_input(
                        super::super::interaction_input::CursorPublication::controller(),
                    );
                    run_cursor_fixture(&mut runtime, ViewCommand::LineDown, None);
                    if runtime.frame.input.pending_cursor.is_some() {
                        break;
                    }
                    present_cursor_frame(&mut runtime, width);
                }
                assert!(
                    runtime.frame.input.pending_cursor.is_some(),
                    "{} width {width}",
                    mode.name.local
                );
                let previous_serial = runtime.frame.display.presenter.presented_serial();
                let old_witness = runtime
                    .frame
                    .display
                    .canvas
                    .positions
                    .diagnostic_owner(
                        &runtime
                            .navigation
                            .position_witness(runtime.frame.display.presented)
                            .unwrap(),
                    )
                    .unwrap()
                    .clone();
                let old_cell = runtime
                    .frame
                    .display
                    .canvas
                    .positions
                    .edge_cell(&old_witness, true)
                    .unwrap();
                let old_pointer = runtime.frame.display.canvas.positions.pointer_cell(
                    &old_witness,
                    old_cell.row,
                    old_cell.column,
                );
                let previous = runtime
                    .navigation
                    .source_view
                    .as_ref()
                    .map_or_else(
                        || runtime.navigation.app.character_hit(),
                        |view| view.character_hit(),
                    )
                    .unwrap();
                let deadline = Instant::now() + Duration::from_secs(5);
                let draft = loop {
                    if let Some(view) = runtime.navigation.source_view.as_mut() {
                        view.poll();
                    }
                    if let Some(draft) =
                        super::super::frame_present::prepare_owned(&mut runtime, false, false)
                            .unwrap()
                    {
                        break draft;
                    }
                    assert!(Instant::now() < deadline);
                    std::thread::sleep(Duration::from_millis(1));
                };
                assert!(runtime.frame.input.pending_cursor.is_none());
                assert_eq!(
                    runtime.frame.display.presenter.presented_serial(),
                    previous_serial
                );
                assert_eq!(
                    runtime.frame.display.canvas.positions.pointer_cell(
                        &old_witness,
                        old_cell.row,
                        old_cell.column
                    ),
                    old_pointer
                );
                let next = runtime
                    .navigation
                    .source_view
                    .as_ref()
                    .map_or_else(
                        || runtime.navigation.app.character_hit(),
                        |view| view.character_hit(),
                    )
                    .unwrap();
                assert!(
                    next.byte > previous.byte,
                    "{} width {width}",
                    mode.name.local
                );
                assert!(runtime.frame.display.canvas.cursor().is_some());
                let mut output = Output::default();
                runtime
                    .frame
                    .display
                    .presenter
                    .present(&mut output, &mut runtime.frame.display.canvas)
                    .unwrap();
                assert_eq!((output.writes, output.flushes), (1, 1));
                assert_eq!(
                    runtime.frame.display.presenter.presented_serial(),
                    previous_serial.map(|serial| serial + 1)
                );
                assert!(runtime
                    .frame
                    .display
                    .canvas
                    .positions
                    .current(&runtime.navigation.position_witness(draft.layout).unwrap()));
                let point = cursor_hit(&runtime);
                super::super::cursor_dispatch::run(&mut runtime, ViewCommand::LineDown, None);
                assert_eq!(
                    cursor_hit(&runtime),
                    point,
                    "synthetic redispatch has no admission"
                );
            }
        }
    }

    #[test]
    fn frame_preview_adoption_preserves_an_unkeyed_deferred_command() {
        let fixture = Fixture::new("deferred-frame-preview-adoption");
        let mut session = session(&fixture, 100);
        let document = session.navigation.app.buffer.prepared_document().clone();
        let mut picker = super::super::mark_picker::MarkPicker::new(
            &session.navigation,
            &document,
            super::super::mark_picker::Ring::Global,
        );
        picker.preview.select(
            super::super::preview::Target {
                key: (fixture.path("prepared-preview.org"), None),
                landing: super::super::preview::Landing::Start,
                text: Some(std::sync::Arc::new(
                    crate::document::Projection::generated(
                        "* Ready preview\nbody\n".into(),
                        Vec::new(),
                    )
                    .into(),
                )),
                preparation: None,
                search: None,
            },
            &mut session.navigation,
        );
        picker.preview.wait_loaded();
        picker.preview.pending_accept = true;
        session.frame.input.overlay = Overlay::MarkPicker(Box::new(picker));
        session.frame.input.deferred_command = Some(ViewCommand::Recenter);
        assert!(session.frame.input.deferred_event.is_none());
        assert!(!admit_frame_previews(&mut session));
        assert_eq!(
            session.frame.input.deferred_command,
            Some(ViewCommand::Recenter)
        );
        assert!(session.frame.input.deferred_event.is_none());
        assert!(
            session
                .frame
                .input
                .overlay
                .preview_mut()
                .unwrap()
                .pending_accept
        );
        session.frame.input.deferred_command = None;
        assert!(admit_frame_previews(&mut session));
        assert_eq!(
            session.frame.input.deferred_event,
            Some(InputEvent::synthetic(Event::Key(KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::NONE,
            ))))
        );
    }

    #[test]
    fn warmed_frame_preview_adoption_allocates_nothing_and_keeps_the_host_selection() {
        let fixture = Fixture::new("idle-frame-preview-adoption");
        for width in [100, 54] {
            let mut session = session(&fixture, width);
            let opening = entry_view::Opening::start(
                &session.navigation,
                &crate::mode::DIRECTORY_MODE,
                fixture.root.clone(),
                session.frame.display.requested,
            )
            .unwrap();
            let deadline = Instant::now() + Duration::from_secs(10);
            while opening.poll(&mut session.navigation).is_none() {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(1));
            }
            while session.navigation.app.entries.as_ref().unwrap().waiting() {
                admit_frame_previews(&mut session);
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(1));
            }
            session.navigation.app.entries.as_mut().unwrap().command(
                ViewCommand::MenuNext,
                KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
            );
            while session.navigation.app.entries.as_ref().unwrap().waiting() {
                admit_frame_previews(&mut session);
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(1));
            }
            let selected = session
                .navigation
                .app
                .entries
                .as_ref()
                .unwrap()
                .selected_target()
                .cloned();
            assert!(selected.is_some());
            for covered in [false, true] {
                if covered {
                    session.frame.input.overlay = Overlay::CommandPalette(
                        super::super::command_palette::CommandPalette::new(
                            &session.frame.input.keymap,
                            session.navigation.major_mode(),
                        ),
                    );
                }
                for _ in 0..8 {
                    admit_frame_previews(&mut session);
                }
                let generation = session
                    .navigation
                    .app
                    .entries
                    .as_ref()
                    .unwrap()
                    .pointer_generation();
                let owner = session.navigation.selected_window_ref();
                let ((), allocations) = crate::alloc_count::count_allocations(|| {
                    for _ in 0..100 {
                        admit_frame_previews(&mut session);
                    }
                });
                assert_eq!(allocations, 0);
                let entries = session.navigation.app.entries.as_ref().unwrap();
                assert_eq!(entries.selected_target(), selected.as_ref());
                assert_eq!(entries.pointer_generation(), generation);
                assert_eq!(session.navigation.selected_window_ref(), owner);
                assert!(session.frame.input.deferred_event.is_none());
            }
        }
    }

    #[test]
    fn parked_rust_preview_hold_advances_before_frame_draw() {
        use crate::event_trace::{self as trace, Record};
        use window::ResponsivePolicy;
        if !crate::test_fixtures::run_isolated(
            "tui::frame_state::tests::parked_rust_preview_hold_advances_before_frame_draw",
            |_| {},
        ) {
            return;
        }
        let mut reader = trace::start_session(256, 64, Instant::now()).unwrap();
        let mut records = Vec::new();
        let cause = trace::Context::root(trace::new_event_id());
        let _cause = trace::context_guard(cause);
        let fixture = Fixture::new("parked-rust-preview-hold");
        fs::write(
            fixture.path("preview-file.rs"),
            (0..100)
                .map(|line| format!("// ROW_{line:03} preview content\n"))
                .collect::<String>(),
        )
        .unwrap();
        let mut session = session(&fixture, 160);
        let origin = session.frame.selection.selected();
        session.run_window_command(ViewCommand::SplitWindowRight);
        session.run_window_command(ViewCommand::OtherWindow);
        let directory_window = session.frame.selection.selected();
        let opening = entry_view::Opening::start(
            &session.navigation,
            &crate::mode::DIRECTORY_MODE,
            fixture.root.clone(),
            session.frame.display.requested,
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while opening.poll(&mut session.navigation).is_none() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        let local = session.navigation.app.frame_layout();
        let entries = session.navigation.app.entries.as_mut().unwrap();
        entries.fit(local);
        while entries.waiting() {
            entries.poll();
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        // Move from the initial root to a file before testing its preview
        // or movement among file rows.
        entries.command(
            ViewCommand::MenuNext,
            KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
        );
        assert_ne!(entries.selected_target().unwrap().0, fixture.root);
        while entries.waiting() {
            entries.poll();
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        for character in "preview-file.rs".chars() {
            session.navigation.app.entries.as_mut().unwrap().command(
                ViewCommand::InputSelfInsert,
                KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE),
            );
        }
        while session.navigation.app.entries.as_ref().unwrap().waiting() {
            session.navigation.app.entries.as_mut().unwrap().poll();
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        let preview_id = session
            .navigation
            .app
            .entries
            .as_mut()
            .unwrap()
            .preview_for_test()
            .timing_context_for_test()
            .unwrap()
            .event_id;
        session.frame.input.interaction_timing.external(
            cause.event_id,
            super::interaction_statistics::Kind::Key,
            Instant::now(),
            false,
        );
        session.activate_key_modes();
        session.run_window_command(ViewCommand::OtherWindow);
        assert_eq!(session.frame.selection.selected(), origin);
        fit_active_view(
            session.frame.display.requested,
            &mut session.navigation.app,
            session.navigation.source_view.as_mut(),
            &mut session.navigation.stage_rx,
        );
        let draft = loop {
            if let Some(draft) = frame_present::prepare_owned(&mut session, false, false).unwrap() {
                break draft;
            }
            preparation::advance_stage(
                &mut session.navigation.stage_rx,
                &mut session.navigation.app,
            );
            session.poll_other_window_geometry();
            session.poll_other_windows();
            assert!(
                Instant::now() < deadline,
                "selected pending={}, parked pending={}, held={}",
                session.navigation.window().geometry_pending(),
                session.other_window_geometry_pending(),
                session.hold_visible_window_frame(Instant::now())
            );
            std::thread::yield_now();
        };
        frame_present::publish(
            frame_present::PresentFacets {
                navigation: &mut session.navigation,
                frame: &mut session.frame,
                messages: &mut session.messages,
            },
            &mut TestOutput::new(),
            draft,
            None,
        )
        .unwrap();
        frame_present::verify_presented(&mut session, "parked preview exact flush").unwrap();
        let layout = session.frame.display.presented;
        append_trace(&mut reader, &mut records);
        let ended = records
            .iter()
            .find_map(|record| match record {
                Record::EventEnded {
                    id,
                    outcome: trace::Outcome::Presented,
                    ended,
                    ..
                } if *id == preview_id => Some(*ended),
                _ => None,
            })
            .expect("parked preview completes at its real flush");
        let serial = session.frame.display.presenter.presented_serial();
        assert!(records.iter().any(|record| matches!(record,
            Record::Presentation { id, at, serial: actual, .. }
            if *id == cause.event_id && *at == ended && Some(*actual) == serial)));
        let other = session
            .frame
            .display
            .others
            .iter()
            .find(|other| other.window == directory_window)
            .copied()
            .unwrap();
        let preview = ResponsivePolicy::entry_preview(
            other.rects.body,
            super::window::EntryPreviewPlacement::Responsive,
        )
        .preview;
        let preview = super::window::AuxiliaryAllocation::inset(preview)
            .layout(other)
            .rects
            .body;
        let reference = session.reference(directory_window);
        let before = session
            .navigation
            .parked_entry_window(reference)
            .unwrap()
            .2
            .preview_top_for_test();
        let wheel = MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: preview.x as u16,
            row: preview.y.saturating_add(1) as u16,
            modifiers: KeyModifiers::NONE,
        };
        assert!(matches!(
            session.other_window_input(wheel),
            OtherWindowInput::Consumed
        ));
        assert!(session.other_window_geometry_pending());
        // A held frame cannot reach the post-draw background poll. Its
        // pre-draw geometry collector must release the auxiliary itself.
        while session.other_window_geometry_pending() {
            session.poll_other_window_geometry();
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        let entries = session.navigation.parked_entry_window(reference).unwrap().2;
        assert!(entries
            .selected_target()
            .unwrap()
            .0
            .ends_with("preview-file.rs"));
        assert!(entries.preview_top_for_test() > before);
        assert_eq!(session.frame.selection.selected(), origin);
        session.draw_other_windows(layout).unwrap();
        let text: String = (0..30)
            .map(|row| session.frame.display.canvas.row_text(row))
            .collect();
        assert!(text.contains("ROW_001"), "{text}");
        assert!(!text.contains("ROW_000"), "{text}");
    }

    #[test]
    fn wheel_moves_a_parked_directory_without_focus_or_carrier_scroll() {
        use window::ResponsivePolicy;
        let fixture = Fixture::new("parked-directory-wheel");
        let mut session = session(&fixture, 101);
        let origin = session.frame.selection.selected();
        session.run_window_command(ViewCommand::SplitWindowRight);
        session.run_window_command(ViewCommand::OtherWindow);
        let directory_window = session.frame.selection.selected();
        let opening = entry_view::Opening::start(
            &session.navigation,
            &crate::mode::DIRECTORY_MODE,
            fixture.root.clone(),
            session.frame.display.requested,
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while opening.poll(&mut session.navigation).is_none() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        let local = session.navigation.app.frame_layout();
        let entries = session.navigation.app.entries.as_mut().unwrap();
        entries.fit(local);
        while entries.waiting() {
            entries.poll();
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        // Move from the initial root to a file before testing its preview
        // or movement among file rows.
        entries.command(
            ViewCommand::MenuNext,
            KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
        );
        assert_ne!(entries.selected_target().unwrap().0, fixture.root);
        while entries.waiting() {
            entries.poll();
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        session.activate_key_modes();
        session.run_window_command(ViewCommand::OtherWindow);
        assert_eq!(session.frame.selection.selected(), origin);
        let layout = session
            .navigation
            .app
            .frame_layout()
            .placed(window::Placement {
                x: 0,
                frame_width: 101,
            });
        session.frame.display.canvas = Canvas::new(101, 30);
        session.frame.display.canvas.begin_frame(101, 30);
        session
            .navigation
            .app
            .draw_in(&mut session.frame.display.canvas, layout)
            .unwrap();
        session.draw_other_windows(layout).unwrap();
        session.stage_other_entry_rows();
        session
            .frame
            .display
            .presenter
            .present(&mut Vec::new(), &mut session.frame.display.canvas)
            .unwrap();
        session.commit_other_entry_rows();
        session.frame.display.presented = layout;
        let other = session
            .frame
            .display
            .others
            .iter()
            .find(|other| other.window == directory_window)
            .copied()
            .unwrap();
        let allocation = ResponsivePolicy::entry_preview(
            other.rects.body,
            super::window::EntryPreviewPlacement::Responsive,
        )
        .entries;
        let wheel = MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: allocation.x as u16,
            row: allocation.y as u16,
            modifiers: KeyModifiers::NONE,
        };
        assert!(matches!(
            session.other_window_input(wheel),
            OtherWindowInput::Consumed
        ));
        let reference = session.reference(directory_window);
        assert!(session
            .navigation
            .parked_entry_window(reference)
            .unwrap()
            .2
            .selected_target()
            .unwrap()
            .0
            .ends_with("b.org"));
        assert_eq!(session.frame.selection.selected(), origin);
        assert_eq!(session.navigation.app.top, 0);
        let carrier_top = |session: &mut SessionRuntime| {
            session
                .navigation
                .parked_view_mut(reference)
                .unwrap()
                .companion_view()
                .window_rows()
                .top
        };
        assert_eq!(carrier_top(&mut session), 0);
        assert!(session.other_windows_waiting());
        while session.other_windows_waiting() {
            session.poll_other_windows();
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        session.draw_other_windows(layout).unwrap();
        let preview_text: String = (0..30)
            .map(|row| session.frame.display.canvas.row_text(row))
            .collect();
        assert!(preview_text.contains("Beta"), "{preview_text}");
        session.stage_other_entry_rows();
        session
            .frame
            .display
            .presenter
            .present(&mut Vec::new(), &mut session.frame.display.canvas)
            .unwrap();
        session.commit_other_entry_rows();
        let preview = ResponsivePolicy::entry_preview(
            other.rects.body,
            super::window::EntryPreviewPlacement::Responsive,
        )
        .preview;
        let preview = super::window::AuxiliaryAllocation::inset(preview)
            .layout(other)
            .rects
            .body;
        let preview_top = |session: &mut SessionRuntime| {
            session
                .navigation
                .parked_entry_window(reference)
                .unwrap()
                .2
                .preview_top_for_test()
        };
        let before_preview_top = preview_top(&mut session);
        session.other_window_input(MouseEvent {
            column: preview.x as u16,
            row: preview.y.saturating_add(1) as u16,
            ..wheel
        });
        assert!(session
            .navigation
            .parked_entry_window(reference)
            .unwrap()
            .2
            .selected_target()
            .unwrap()
            .0
            .ends_with("b.org"));
        assert!(preview_top(&mut session) > before_preview_top);
        assert_eq!(session.frame.selection.selected(), origin);
        assert_eq!(carrier_top(&mut session), 0);
        let up = MouseEvent {
            kind: MouseEventKind::ScrollUp,
            ..wheel
        };
        for _ in 0..3 {
            session.other_window_input(up);
        }
        assert!(session
            .navigation
            .parked_entry_window(reference)
            .unwrap()
            .2
            .selected_target()
            .unwrap()
            .0
            .ends_with("a.org"));
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                session.stage_other_entry_rows();
                session.commit_other_entry_rows();
            }
        });
        assert_eq!(allocations, 0);
        session.frame.display.presenter.invalidate();
        session.other_window_input(wheel);
        assert!(session
            .navigation
            .parked_entry_window(reference)
            .unwrap()
            .2
            .selected_target()
            .unwrap()
            .0
            .ends_with("a.org"));
        assert_eq!(session.frame.selection.selected(), origin);
    }

    #[test]
    fn a_press_leaves_a_window_whose_tree_has_focus() {
        let fixture = Fixture::new("tree-press");
        let mut session = session(&fixture, 160);
        session.run_window_command(ViewCommand::SplitWindowRight);
        refit(&mut session);
        let origin = session.frame.selection.selected();
        // A window narrower than the pair rule shows the summoned tree whole,
        // with focus.
        window::companion_command(&mut session.navigation.app, ViewCommand::ToggleTree);
        assert!(window::CompanionView::tree_focused(&session.navigation.app));
        let layout = session
            .navigation
            .app
            .frame_layout()
            .placed(window::Placement {
                x: 0,
                frame_width: 160,
            });
        assert!(layout.tree);
        session.frame.display.canvas = Canvas::new(160, 30);
        session.draw_other_windows(layout).unwrap();
        let press = MouseEvent {
            kind: MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: 110,
            row: 14,
            modifiers: KeyModifiers::NONE,
        };
        assert!(matches!(
            session.other_window_input(press),
            OtherWindowInput::Selected
        ));
        assert_ne!(session.frame.selection.selected(), origin);
    }

    #[test]
    fn a_press_on_the_other_window_waits_for_a_pending_stage() {
        let fixture = Fixture::new("stage-press");
        let mut session = session(&fixture, 101);
        session.run_window_command(ViewCommand::SplitWindowRight);
        refit(&mut session);
        let origin = session.frame.selection.selected();
        let layout = session
            .navigation
            .app
            .frame_layout()
            .placed(window::Placement {
                x: 0,
                frame_width: 101,
            });
        session.frame.display.canvas = Canvas::new(101, 30);
        session.draw_other_windows(layout).unwrap();
        session.navigation.stage_rx = Some(spawn_view_update(&session.navigation.app));
        assert!(session.navigation.staging());
        let press = MouseEvent {
            kind: MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: 70,
            row: 5,
            modifiers: KeyModifiers::NONE,
        };
        assert!(matches!(
            session.other_window_input(press),
            OtherWindowInput::Consumed
        ));
        assert_eq!(
            session.frame.selection.selected(),
            origin,
            "not lost, not yet"
        );
        assert!(matches!(
            session.frame.input.window_wait,
            Some(WindowWait::Press(Event::Mouse(held))) if held == press
        ));
        // Once the stage lands the press replays and selects the other window.
        session.navigation.stage_rx = None;
        session.release_window_wait();
        assert_eq!(
            session.frame.input.deferred_event,
            Some(InputEvent::synthetic(Event::Mouse(press)))
        );
        assert!(matches!(
            session.other_window_input(press),
            OtherWindowInput::Selected
        ));
        assert_ne!(session.frame.selection.selected(), origin);
    }

    /// Two windows side by side on a file with one link, drawn at 120
    /// columns: the session, the selected and the other window, and where
    /// the link is drawn in each (left column, right column, row).
    struct LinkSplit {
        session: SessionRuntime,
        selected: WindowId,
        other: WindowId,
        left: usize,
        right: usize,
        row: usize,
        _fixture: Fixture,
    }

    const LINK_SPLIT_WIDTH: usize = 120;

    fn link_split(name: &str) -> LinkSplit {
        link_split_at(name, LINK_SPLIT_WIDTH)
    }

    fn link_split_at(name: &str, width: usize) -> LinkSplit {
        let fixture = Fixture::new(name);
        let mut text = String::from("* Links\nSee [[https://example.com/x][the site]] here.\n");
        for line in 0..40 {
            text.push_str(&format!("* Filler {line}\nText {line}\n"));
        }
        fs::write(fixture.path("links.org"), text).unwrap();
        let mut session = session_on(&fixture, "links.org", width, TEST_MINIMUM);
        let selected = session.frame.selection.selected();
        session.run_window_command(ViewCommand::SplitWindowRight);
        refit(&mut session);
        let other = session.frame.selection.windows().next(selected).unwrap();
        // The link's cells in each window, as drawn.
        let link_at = |session: &SessionRuntime, from: usize| {
            let canvas = &session.frame.display.canvas;
            (0..30)
                .find_map(|y| {
                    let text: Vec<char> = canvas.row_text(y).chars().collect();
                    (from..text.len().saturating_sub(3))
                        .find(|&x| text[x..x + 4].iter().collect::<String>() == "the ")
                        .map(|x| (x, y))
                })
                .expect("the link is drawn")
        };
        draw_frame(&mut session, width);
        let split = session.frame.display.others[0].rects.total.x;
        let (left, row) = link_at(&session, 0);
        let (right, _) = link_at(&session, split);
        LinkSplit {
            session,
            selected,
            other,
            left,
            right,
            row,
            _fixture: fixture,
        }
    }

    #[test]
    fn inactive_control_link_press_selects_before_replay() {
        let LinkSplit {
            mut session,
            selected,
            other,
            left,
            row,
            _fixture,
            ..
        } = link_split("other-link-press");
        assert!(session.select_window(other));
        let current = draw_frame(&mut session, LINK_SPLIT_WIDTH);
        session.frame.display.presented = current;
        session.frame.display.canvas.positions.completed();
        session.commit_parked_link_witnesses();
        session.frame.display.redraw = true; // An echo repaint does not move the link.
        let press = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: left as u16,
            row: row as u16,
            modifiers: KeyModifiers::CONTROL,
        };
        let parked = session.frame.display.others[0];
        let routed = parked.route_mouse(press).unwrap();
        assert!(session
            .navigation
            .parked_view(session.reference(selected))
            .unwrap()
            .presented_link(routed.event, parked, routed.target)
            .is_some());
        assert!(matches!(
            session.other_window_input(press),
            OtherWindowInput::Selected
        ));
        assert_eq!(session.frame.selection.selected(), selected);
        assert_eq!(
            session
                .frame
                .input
                .replay_after_present
                .as_ref()
                .and_then(|replay| match replay {
                    ReplayAfterPresent::Link(press) => Some(press.link.target.as_str()),
                    ReplayAfterPresent::Press(_) => None,
                }),
            Some("https://example.com/x")
        );
    }

    #[test]
    fn inactive_link_replay_keeps_its_accepted_target_and_rejects_a_changed_projection() {
        for width in [86, 120] {
            for changed in [false, true] {
                let LinkSplit {
                    mut session,
                    selected,
                    other,
                    left,
                    row,
                    _fixture,
                    ..
                } = link_split_at(&format!("link-replay-{width}-{changed}"), width);
                assert!(session.select_window(other));
                session.frame.display.presented = draw_frame(&mut session, width);
                session.frame.display.canvas.positions.completed();
                session.commit_parked_link_witnesses();
                let press = MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: left as u16,
                    row: row as u16,
                    modifiers: KeyModifiers::CONTROL,
                };
                assert!(matches!(
                    session.other_window_input(press),
                    OtherWindowInput::Selected
                ));
                assert_eq!(session.frame.selection.selected(), selected);
                if changed {
                    // The next frame shows a different target at the old cell.
                    let replacement = OutlineDocument::from_source(
                        &crate::mode::ORG_MODE,
                        "* Links\nSee [[https://example.com/changed][the site]] here.\n",
                        &_fixture.path("links.org"),
                    );
                    session.navigation.app = App::from_document(
                        &replacement,
                        &_fixture.path("links.org"),
                        width / 2,
                        30,
                    );
                }
                let layout = draw_frame(&mut session, width);
                session.frame.display.canvas.positions.completed();
                let accepted = session.take_presented_link(layout);
                if changed {
                    assert!(accepted.is_none(), "{width}: changed target was rejected");
                } else {
                    assert_eq!(accepted.unwrap().target, "https://example.com/x");
                }
                assert!(session.frame.input.replay_after_present.is_none());
            }
        }
    }

    #[test]
    fn inactive_link_press_uses_its_named_pointer_binding() {
        for (name, binding, expected_other) in [
            (
                "rebound-ordinary",
                "<document-link> C-<down-mouse-1>",
                false,
            ),
            ("rebound-other", "<document-link> M-<down-mouse-1>", true),
        ] {
            let LinkSplit {
                mut session,
                other,
                left,
                row,
                _fixture,
                ..
            } = link_split(name);
            session
                .frame
                .input
                .keymap
                .bind_kbd(
                    binding,
                    if expected_other {
                        ViewCommand::OpenLinkOtherWindow
                    } else {
                        ViewCommand::MouseFollowLink
                    },
                )
                .unwrap();
            assert!(session.select_window(other));
            session.frame.display.presented = draw_frame(&mut session, LINK_SPLIT_WIDTH);
            session.frame.display.canvas.positions.completed();
            session.commit_parked_link_witnesses();
            let press = MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: left as u16,
                row: row as u16,
                modifiers: if expected_other {
                    KeyModifiers::ALT
                } else {
                    KeyModifiers::CONTROL
                },
            };
            assert!(matches!(
                session.other_window_input(press),
                OtherWindowInput::Selected
            ));
            assert_eq!(
                matches!(
                    session.frame.input.replay_after_present.as_ref(),
                    Some(ReplayAfterPresent::Link(_))
                ),
                expected_other,
                "{name}"
            );
        }
    }

    #[test]
    fn pending_inactive_link_keeps_its_original_projection_proof() {
        for changed in [false, true] {
            let LinkSplit {
                mut session,
                selected,
                other,
                left,
                row,
                _fixture,
                ..
            } = link_split(&format!("pending-link-{changed}"));
            assert!(session.select_window(other));
            session.frame.display.presented = draw_frame(&mut session, LINK_SPLIT_WIDTH);
            session.frame.display.canvas.positions.completed();
            session.commit_parked_link_witnesses();
            let press = MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: left as u16,
                row: row as u16,
                modifiers: KeyModifiers::CONTROL,
            };
            session.frame.input.window_wait =
                session.accepted_other_link(press).map(WindowWait::Link);
            assert!(matches!(
                session.frame.input.window_wait.as_ref(),
                Some(WindowWait::Link(_))
            ));
            if changed {
                parked_app(&mut session, selected).top += 1;
            }
            session.release_window_wait();
            assert!(session.frame.input.window_wait.is_none());
            assert_eq!(session.frame.selection.selected() == selected, !changed);
            assert_eq!(
                matches!(
                    session.frame.input.replay_after_present.as_ref(),
                    Some(ReplayAfterPresent::Link(_))
                ),
                !changed
            );
        }
    }

    #[test]
    fn inactive_link_requires_the_presented_projection_at_narrow_and_wide_widths() {
        for width in [86, 120] {
            for changed in ["viewport", "projection", "snapshot"] {
                let LinkSplit {
                    mut session,
                    selected,
                    other,
                    left,
                    row,
                    _fixture,
                    ..
                } = link_split_at(&format!("link-witness-{width}-{changed}"), width);
                assert!(session.select_window(other));
                session.frame.display.presented = draw_frame(&mut session, width);
                session.frame.display.canvas.positions.completed();
                session.commit_parked_link_witnesses();
                let layout = session.frame.display.others[0];
                assert!(session.link_witness_current(layout));
                match changed {
                    "viewport" => parked_app(&mut session, selected).top += 1,
                    "projection" => parked_app(&mut session, selected).reflow(width / 2 - 2, 30),
                    "snapshot" => {
                        let replacement = OutlineDocument::from_source(
                            &crate::mode::ORG_MODE,
                            "* Links\nSee [[https://example.com/other][the site]] here.\n",
                            &_fixture.path("links.org"),
                        );
                        *parked_app(&mut session, selected) = App::from_document(
                            &replacement,
                            &_fixture.path("links.org"),
                            width / 2,
                            30,
                        );
                    }
                    _ => unreachable!(),
                }
                assert!(!session.link_witness_current(layout), "{width}: {changed}");
                let press = MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: left as u16,
                    row: row as u16,
                    modifiers: KeyModifiers::CONTROL,
                };
                assert!(matches!(
                    session.other_window_input(press),
                    OtherWindowInput::Consumed
                ));
                assert_eq!(session.frame.selection.selected(), other);
            }
        }
    }

    #[test]
    fn warm_parked_link_witness_commit_and_check_do_not_allocate() {
        let LinkSplit {
            mut session, other, ..
        } = link_split("link-witness-alloc");
        assert!(session.select_window(other));
        session.frame.display.presented = draw_frame(&mut session, LINK_SPLIT_WIDTH);
        session.commit_parked_link_witnesses();
        let layout = session.frame.display.others[0];
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..20 {
                session.commit_parked_link_witnesses();
                assert!(session.link_witness_current(layout));
            }
        });
        assert_eq!(allocations, 0);
    }

    fn moved(column: usize, row: usize) -> MouseEvent {
        MouseEvent {
            kind: MouseEventKind::Moved,
            column: column as u16,
            row: row as u16,
            modifiers: KeyModifiers::NONE,
        }
    }

    #[test]
    fn motion_over_an_unchanged_hovered_link_does_not_allocate() {
        let LinkSplit {
            mut session,
            selected,
            other,
            left,
            right,
            row,
            _fixture,
        } = link_split("hover-alloc");
        // Along the other window's link: hovered once, then unchanged.
        session.other_window_input(moved(right, row));
        let along_other = |session: &mut SessionRuntime| {
            for column in [right, right + 1, right + 2] {
                session.pointer_at(moved(column, row));
                std::hint::black_box(session.other_window_input(moved(column, row)));
            }
        };
        along_other(&mut session);
        let (_, allocations) = crate::alloc_count::count_allocations(|| along_other(&mut session));
        assert_eq!(allocations, 0);
        assert!(parked_app(&mut session, other).hovered_link.is_some());
        // Along the selected window's link, through its own hover update.
        let body = session
            .navigation
            .app
            .frame_layout()
            .body_input(window::MouseTarget::Window(selected));
        assert!(session
            .navigation
            .app
            .update_hover_in(moved(left, row), body));
        let along_selected = |session: &mut SessionRuntime| {
            for column in [left, left + 1, left + 2] {
                std::hint::black_box(
                    session
                        .navigation
                        .app
                        .update_hover_in(moved(column, row), body),
                );
            }
        };
        along_selected(&mut session);
        let (_, allocations) =
            crate::alloc_count::count_allocations(|| along_selected(&mut session));
        assert_eq!(allocations, 0);
        assert_eq!(
            session.navigation.app.echo_message.as_deref(),
            Some("https://example.com/x")
        );
    }

    #[test]
    fn a_document_view_clears_its_link_and_header_hover() {
        let LinkSplit {
            mut session,
            _fixture,
            ..
        } = link_split("hover-clear");
        super::super::buffer::check_clear_link_hover(&mut session.navigation.app);
    }

    #[test]
    fn a_divider_press_ends_link_hover_in_both_windows() {
        use crossterm::event::MouseButton::Left;
        let LinkSplit {
            mut session,
            selected,
            other,
            left,
            right,
            row,
            _fixture,
        } = link_split("hover-divider");
        session.frame.display.presented =
            session
                .navigation
                .app
                .frame_layout()
                .placed(window::Placement {
                    x: 0,
                    frame_width: LINK_SPLIT_WIDTH,
                });
        let divider = session.frame.display.others[0].rects.total.x - 1;
        // Hover the other window's link, then the selected window's.
        session.other_window_input(moved(right, row));
        assert!(parked_app(&mut session, other).hovered_link.is_some());
        let body = session
            .navigation
            .app
            .frame_layout()
            .body_input(window::MouseTarget::Window(selected));
        session
            .navigation
            .app
            .update_hover_in(moved(left, row), body);
        assert!(session.navigation.app.hovered_link.is_some());
        // A press on the divider, with no motion before it, then a drag.
        session.frame.display.redraw = false;
        assert!(session.divider_input(mouse(MouseEventKind::Down(Left), divider as u16, 5)));
        assert!(session.frame.input.divider_drag.is_some());
        assert!(session.frame.display.redraw);
        assert!(session.navigation.app.hovered_link.is_none());
        assert!(session.navigation.app.echo_message.is_none());
        assert_eq!(session.frame.input.hover_window, None);
        assert!(parked_app(&mut session, other).hovered_link.is_none());
        session.divider_input(mouse(MouseEventKind::Drag(Left), divider as u16 + 4, 5));
        session.divider_input(mouse(MouseEventKind::Up(Left), divider as u16 + 4, 5));
        assert!(session.navigation.app.hovered_link.is_none());
        assert_eq!(other_hover_echo(&session.navigation, &session.frame), None);
    }

    #[test]
    fn link_hover_stays_live_under_a_picker_and_ends_under_a_confirmation() {
        let LinkSplit {
            mut session,
            other,
            left,
            right,
            row,
            _fixture,
            ..
        } = link_split("hover-picker");
        let hovered = |session: &mut SessionRuntime| {
            let lit = parked_app(session, other).hovered_link.is_some();
            assert_eq!(session.frame.input.hover_window.is_some(), lit);
            lit
        };
        let pointer = |session: &mut SessionRuntime, column: usize, row: usize| {
            session.pointer_at(moved(column, row));
            session.other_window_input(moved(column, row));
        };
        pointer(&mut session, right, row);
        assert!(hovered(&mut session));
        // A picker opens (C-x b): the pointer moving onto plain text in the
        // other window ends the hover, and onto the link lights it again, as
        // Emacs keeps mouse-face live while the minibuffer is open.
        session.frame.input.overlay = Overlay::CommandPalette(CommandPalette::new(
            &session.frame.input.keymap,
            &crate::mode::ORG_MODE,
        ));
        pointer(&mut session, right + 20, row + 3);
        assert!(!hovered(&mut session));
        pointer(&mut session, right, row);
        assert!(hovered(&mut session));
        // The same in the selected window, whose input the picker takes.
        session.frame.display.presented =
            session
                .navigation
                .app
                .frame_layout()
                .placed(window::Placement {
                    x: 0,
                    frame_width: LINK_SPLIT_WIDTH,
                });
        let selected_motion = |session: &mut SessionRuntime, column: usize, row: usize| {
            let routed = session
                .frame
                .display
                .presented
                .route_mouse(moved(column, row))
                .unwrap();
            session.overlay_motion(routed);
            session.navigation.app.hovered_link.is_some()
        };
        assert!(selected_motion(&mut session, left, row));
        assert!(!selected_motion(&mut session, left + 20, row + 3));
        assert!(selected_motion(&mut session, left, row));
        // A confirmation window covers the windows: the hover ends in both
        // windows (the selected one's link may be the one just clicked) and
        // nothing under it lights.
        assert!(selected_motion(&mut session, left, row));
        session.frame.input.overlay = Overlay::Confirm(Confirmation::new(
            ConfirmAction::OpenUrl("https://example.com".into()),
            Instant::now(),
        ));
        session.frame.display.redraw = false;
        pointer(&mut session, right + 1, row);
        assert!(!hovered(&mut session));
        assert!(session.navigation.app.hovered_link.is_none());
        assert!(session.frame.display.redraw);
        pointer(&mut session, right, row);
        assert!(!hovered(&mut session));
        // The selected window's hover ends there too.
        assert!(!selected_motion(&mut session, left, row));
    }

    #[test]
    fn link_hover_follows_the_pointer_into_any_window_and_ends_on_focus_change() {
        use super::super::current_line::cell_background;
        let LinkSplit {
            mut session,
            selected,
            other,
            left,
            right,
            row,
            _fixture,
        } = link_split("hover-any");
        let width = LINK_SPLIT_WIDTH;
        let hover = faces::LINK_HOVER.bg;
        // Hover the selected window's link, as its own mouse path does.
        let body = session
            .navigation
            .app
            .frame_layout()
            .body_input(window::MouseTarget::Window(selected));
        assert!(session
            .navigation
            .app
            .update_hover_in(moved(left, row), body));
        // Onto the other window's link: the selected window's hover ends and
        // the other window's link is highlighted and echoed.
        session.frame.display.redraw = false;
        session.pointer_at(moved(right, row));
        assert!(matches!(
            session.other_window_input(moved(right, row)),
            OtherWindowInput::Consumed
        ));
        assert!(session.navigation.app.hovered_link.is_none());
        assert!(session.frame.display.redraw);
        assert_eq!(session.frame.input.hover_window, Some(other));
        assert_eq!(
            other_hover_echo(&session.navigation, &session.frame),
            Some("https://example.com/x")
        );
        draw_frame(&mut session, width);
        let canvas = &session.frame.display.canvas;
        assert_eq!(cell_background(canvas, row, right), hover);
        assert_ne!(cell_background(canvas, row, left), hover);
        // Off the link, then back onto it, in the same window.
        session.pointer_at(moved(right + 20, row + 3));
        session.other_window_input(moved(right + 20, row + 3));
        assert_eq!(other_hover_echo(&session.navigation, &session.frame), None);
        session.pointer_at(moved(right, row));
        session.other_window_input(moved(right, row));
        assert!(other_hover_echo(&session.navigation, &session.frame).is_some());
        // Back over the selected window: the other window's hover ends.
        session.pointer_at(moved(left + 30, row + 3));
        assert_eq!(session.frame.input.hover_window, None);
        assert!(parked_app(&mut session, other).hovered_link.is_none());
        // A focus change ends a hover in either window: hover the other
        // window's link and the selected one's, then C-x o.
        session.other_window_input(moved(right, row));
        assert!(parked_app(&mut session, other).hovered_link.is_some());
        session.navigation.app.hovered_link = Some((0, 0, 1));
        assert!(session.select_window(other));
        assert_eq!(session.frame.input.hover_window, None);
        assert!(session.navigation.app.hovered_link.is_none());
        assert!(parked_app(&mut session, selected).hovered_link.is_none());
        draw_frame(&mut session, width);
        let canvas = &session.frame.display.canvas;
        for x in 0..width {
            assert_ne!(cell_background(canvas, row, x), hover, "column {x}");
        }
        // Pointer motion across both windows, off their links, and the
        // echo lookup each frame makes allocate nothing.
        let warm = |session: &mut SessionRuntime| {
            for column in [left + 30, right + 20, right + 25, left + 30] {
                session.pointer_at(moved(column, row + 3));
                std::hint::black_box(session.other_window_input(moved(column, row + 3)));
                std::hint::black_box(other_hover_echo(&session.navigation, &session.frame));
            }
        };
        warm(&mut session);
        let (_, allocations) = crate::alloc_count::count_allocations(|| warm(&mut session));
        assert_eq!(allocations, 0);
    }

    #[test]
    fn motion_into_inactive_passive_preview_clears_links_even_under_menu() {
        let LinkSplit {
            mut session,
            selected,
            other,
            left,
            right,
            row,
            _fixture,
        } = link_split("hover-passive-inactive");
        let body = session.frame.display.others[0].rects.body;
        let preview = super::super::canvas::Rect {
            x: body.x + body.width / 2,
            width: body.width - body.width / 2,
            ..body
        };
        session.frame.display.others[0].link_preview = Some(preview);
        let motion = moved(preview.x, preview.y + 2);
        assert!(session.frame.display.others[0]
            .route_mouse(motion)
            .is_none());
        for menu in [false, true] {
            session.frame.input.overlay = Overlay::None;
            session.other_window_input(moved(right, row));
            assert!(parked_app(&mut session, other).hovered_link.is_some());
            let selected_body = session
                .navigation
                .app
                .frame_layout()
                .body_input(window::MouseTarget::Window(selected));
            session
                .navigation
                .app
                .update_hover_in(moved(left, row), selected_body);
            assert!(session.navigation.app.hovered_link.is_some());
            let point = session.navigation.app.source_point().cloned();
            if menu {
                session.frame.input.overlay = Overlay::CommandPalette(CommandPalette::new(
                    &session.frame.input.keymap,
                    &crate::mode::ORG_MODE,
                ));
            }
            session.frame.display.redraw = false;
            session.pointer_at(motion);
            assert!(matches!(
                session.other_window_input(motion),
                OtherWindowInput::Consumed
            ));
            assert!(session.navigation.app.hovered_link.is_none());
            assert!(parked_app(&mut session, other).hovered_link.is_none());
            assert_eq!(session.frame.input.hover_window, None);
            assert_eq!(session.frame.selection.selected(), selected);
            assert_eq!(session.navigation.app.source_point(), point.as_ref());
            assert!(session.frame.display.redraw);
        }
    }

    #[test]
    fn moving_onto_the_other_window_ends_the_selected_window_hover() {
        let fixture = Fixture::new("hover");
        let mut session = session(&fixture, 101);
        session.run_window_command(ViewCommand::SplitWindowRight);
        refit(&mut session);
        let layout = session
            .navigation
            .app
            .frame_layout()
            .placed(window::Placement {
                x: 0,
                frame_width: 101,
            });
        session.frame.display.canvas = Canvas::new(101, 30);
        session.draw_other_windows(layout).unwrap();
        session.navigation.app.hovered_link = Some((0, 0, 1));
        session.frame.display.redraw = false;
        let moved = MouseEvent {
            kind: MouseEventKind::Moved,
            column: 70,
            row: 5,
            modifiers: KeyModifiers::NONE,
        };
        assert!(matches!(
            session.other_window_input(moved),
            OtherWindowInput::Consumed
        ));
        assert!(session.navigation.app.hovered_link.is_none());
        assert!(
            session.frame.display.redraw,
            "the cleared hover is repainted"
        );
    }

    #[test]
    fn ctrl_click_on_another_trees_chrome_or_dirty_frame_keeps_focus() {
        let fixture = Fixture::new("ctrl-tree-focus");
        let mut session = session(&fixture, 210);
        session.run_window_command(ViewCommand::SplitWindowRight);
        refit(&mut session);
        let origin = session.frame.selection.selected();
        let other = session.frame.selection.windows().next(origin).unwrap();
        let reference = session.reference(other);
        let view = session.navigation.parked_view_mut(reference).unwrap();
        window::companion_command(view.companion_view(), ViewCommand::ToggleTree);
        let layout = session
            .navigation
            .app
            .frame_layout()
            .placed(window::Placement {
                x: 0,
                frame_width: 210,
            });
        session.frame.display.canvas = Canvas::new(210, 30);
        session.draw_other_windows(layout).unwrap();
        let tree = session.frame.display.others[0].companion.unwrap();
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: (tree.body.x + 2) as u16,
            row: (tree.body.y + 1) as u16,
            modifiers: KeyModifiers::CONTROL,
        };
        session.frame.display.redraw = false;
        for invalid in [
            MouseEvent {
                row: tree.header.y as u16,
                ..click
            },
            MouseEvent {
                column: (tree.body.x + tree.body.width - 1) as u16,
                ..click
            },
        ] {
            assert!(matches!(
                session.other_window_input(invalid),
                OtherWindowInput::Consumed
            ));
            assert_eq!(session.frame.selection.selected(), origin);
            assert!(session.frame.input.replay_after_present.is_none());
        }
        session.frame.display.redraw = true;
        assert!(matches!(
            session.other_window_input(click),
            OtherWindowInput::Consumed
        ));
        assert_eq!(session.frame.selection.selected(), origin);
        session.frame.display.redraw = false;
        assert!(matches!(
            session.other_window_input(click),
            OtherWindowInput::Selected
        ));
        assert_eq!(session.frame.selection.selected(), other);
        assert!(session.frame.input.replay_after_present.is_some());
    }

    #[test]
    fn the_wheel_over_the_other_window_tree_scrolls_that_tree() {
        let fixture = Fixture::new("tree-wheel");
        let mut session = session(&fixture, 210);
        session.run_window_command(ViewCommand::SplitWindowRight);
        refit(&mut session);
        let origin = session.frame.selection.selected();
        let other = session.frame.selection.windows().next(origin).unwrap();
        let reference = session.reference(other);
        let view = session.navigation.parked_view_mut(reference).unwrap();
        window::companion_command(view.companion_view(), ViewCommand::ToggleTree);
        let layout = session
            .navigation
            .app
            .frame_layout()
            .placed(window::Placement {
                x: 0,
                frame_width: 210,
            });
        session.frame.display.canvas = Canvas::new(210, 30);
        session.draw_other_windows(layout).unwrap();
        let tree = session.frame.display.others[0]
            .companion
            .expect("tree beside");
        let state = |session: &mut SessionRuntime| {
            let view = session
                .navigation
                .parked_view_mut(reference)
                .unwrap()
                .companion_view();
            (view.companion().unwrap().top, view.window_rows().top)
        };
        let (tree_top, contents_top) = state(&mut session);
        let wheel = MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: (tree.body.x + 2) as u16,
            row: (tree.body.y + 2) as u16,
            modifiers: KeyModifiers::NONE,
        };
        for _ in 0..5 {
            session.other_window_input(wheel);
        }
        let (tree_after, contents_after) = state(&mut session);
        assert!(
            tree_after > tree_top,
            "the tree scrolls, not just its contents"
        );
        // Contents follow the tree's selection, as in the selected window.
        assert!(contents_after >= contents_top);
        assert_eq!(session.frame.selection.selected(), origin);
    }

    #[test]
    fn a_window_change_waiting_for_an_open_preserves_named_and_keyed_intent() {
        let fixture = Fixture::new("wait");
        let mut session = session(&fixture, 101);
        let rebound =
            KeyEvent::new_with_kind(KeyCode::Char('w'), KeyModifiers::ALT, KeyEventKind::Repeat);
        for key in [None, Some(rebound)] {
            session.frame.input.window_wait =
                Some(WindowWait::Command(ViewCommand::OtherWindow, key));
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                session.release_window_wait();
            });
            assert_eq!(allocations, 0);
            assert!(session.frame.input.window_wait.is_none());
            assert_eq!(
                session.frame.input.deferred_command,
                Some(ViewCommand::OtherWindow)
            );
            assert_eq!(
                session.frame.input.deferred_event,
                key.map(|key| InputEvent::synthetic(Event::Key(key)))
            );
            session
                .frame
                .input
                .cancel_deferred(ViewCommand::OtherWindow);
            assert!(!session.frame.input.has_deferred_input());
        }
    }

    #[test]
    fn stacked_panel_reconciliation_refits_both_windows_and_restores_the_boundary() {
        let fixture = Fixture::new("stacked-frame-panel");
        for selected_lower in [false, true] {
            let mut runtime = session(&fixture, 54);
            runtime.run_window_command(ViewCommand::SplitWindowBelow);
            if selected_lower {
                runtime.run_window_command(ViewCommand::OtherWindow);
            }
            refit(&mut runtime);
            let plain = runtime.frame.display.leaves.clone();
            runtime
                .navigation
                .window_mut()
                .set_picker(Some(buffer::PickerRows {
                    rows: 3,
                    contents_only: false,
                    current_line: true,
                }));
            runtime.reconcile_window_panels();
            refit(&mut runtime);
            let local = runtime.navigation.app.frame_layout();
            let placed = runtime.frame.place_selected_layout(local);
            let selected = runtime
                .frame
                .display
                .leaves
                .iter()
                .find(|(id, _)| *id == runtime.frame.selection.selected())
                .unwrap()
                .1;
            assert_eq!(placed.rects.modeline.y + 1, selected.y + selected.height);
            assert_eq!(placed.rects.body.height, local.rects.body.height);
            assert_eq!(
                runtime.frame.display.leaves[1].1.y + runtime.frame.display.leaves[1].1.height,
                25
            );
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..100 {
                    runtime.reconcile_window_panels();
                }
            });
            assert_eq!(allocations, 0);
            runtime.navigation.window_mut().set_picker(None);
            runtime.reconcile_window_panels();
            refit(&mut runtime);
            assert_eq!(runtime.frame.display.leaves, plain);
        }
    }

    #[test]
    fn resizing_after_a_closed_panel_uses_the_panel_free_layout() {
        let fixture = Fixture::new("resize-after-panel");
        let mut runtime = session(&fixture, 100);
        for _ in 0..3 {
            runtime.run_window_command(ViewCommand::SplitWindowBelow);
            refit(&mut runtime);
        }
        assert_eq!(runtime.frame.selection.windows().len(), 4);
        let selected = runtime.frame.selection.selected();
        let height = |runtime: &SessionRuntime| {
            runtime
                .frame
                .display
                .leaves
                .iter()
                .find(|(id, _)| *id == selected)
                .unwrap()
                .1
                .height
        };
        let plain = runtime.frame.display.leaves.clone();
        let original = height(&runtime);
        for (command, expected) in [
            (ViewCommand::EnlargeWindow, original + 1),
            (ViewCommand::ShrinkWindow, original),
        ] {
            // A command run from M-x executes after its panel closed but
            // before the frame lays the windows out without that panel.
            runtime
                .navigation
                .window_mut()
                .set_picker(Some(buffer::PickerRows {
                    rows: 3,
                    contents_only: false,
                    current_line: true,
                }));
            runtime.reconcile_window_panels();
            refit(&mut runtime);
            assert_ne!(runtime.frame.display.leaves, plain);
            runtime.navigation.window_mut().set_picker(None);
            runtime.run_window_command(command);
            refit(&mut runtime);
            assert_eq!(height(&runtime), expected, "{command:?} after a panel");
        }
        assert_eq!(runtime.frame.display.leaves, plain);
    }

    #[test]
    fn nested_commands_resize_nearest_axis_and_restore_hidden_windows() {
        let fixture = Fixture::new("nested-commands");
        let mut runtime = session_with_minimum(&fixture, 101, 10);
        let first = runtime.frame.selection.selected();
        runtime.run_window_command(ViewCommand::SplitWindowBelow);
        refit(&mut runtime);
        let lower = runtime.frame.selection.windows().next(first).unwrap();
        runtime.run_window_command(ViewCommand::SplitWindowRight);
        refit(&mut runtime);
        let upper_right = runtime.frame.selection.windows().next(first).unwrap();
        assert_eq!(runtime.frame.selection.windows().len(), 3);
        let before = runtime.frame.display.leaves.clone();
        let point = runtime.navigation.app.source_point().cloned();
        runtime.run_window_command(ViewCommand::EnlargeWindow);
        refit(&mut runtime);
        assert_eq!(
            runtime.frame.display.leaves[0].1.height,
            before[0].1.height + 1
        );
        assert_eq!(
            runtime.frame.display.leaves[1].1.height,
            before[1].1.height + 1
        );
        runtime.run_window_command(ViewCommand::EnlargeWindowHorizontally);
        refit(&mut runtime);
        assert_eq!(
            runtime.frame.display.leaves[0].1.width,
            before[0].1.width + 1
        );
        assert_eq!(runtime.frame.display.leaves[2].1.width, before[2].1.width);
        runtime.run_window_command(ViewCommand::ShrinkWindowHorizontally);
        refit(&mut runtime);
        runtime.run_window_command(ViewCommand::ShrinkWindow);
        refit(&mut runtime);
        assert_eq!(runtime.frame.display.leaves, before);
        assert_eq!(runtime.navigation.app.source_point(), point.as_ref());
        assert!(runtime.select_window(lower));
        refit(&mut runtime);
        runtime.run_window_command(ViewCommand::SplitWindowRight);
        refit(&mut runtime);
        assert_eq!(runtime.frame.selection.windows().len(), 4);
        let full = runtime.frame.display.leaves.clone();
        runtime.lay_out_windows(ScreenSize {
            width: 19,
            height: 6,
        });
        refit(&mut runtime);
        assert_eq!(runtime.frame.display.leaves.len(), 1);
        runtime.run_window_command(ViewCommand::EnlargeWindow);
        assert_eq!(runtime.frame.selection.windows().len(), 4);
        runtime.run_window_command(ViewCommand::SplitWindowBelow);
        assert_eq!(
            runtime.frame.selection.windows().len(),
            4,
            "hidden windows prevent a new split"
        );
        runtime.lay_out_windows(ScreenSize {
            width: 101,
            height: 30,
        });
        refit(&mut runtime);
        assert_eq!(runtime.frame.display.leaves, full);
        if runtime.navigation.staging() {
            land_stage(&mut runtime);
        }
        assert!(runtime.select_window(upper_right));
        refit(&mut runtime);
        if runtime.navigation.staging() {
            land_stage(&mut runtime);
        }
        runtime.run_window_command(ViewCommand::DeleteWindow);
        refit(&mut runtime);
        assert_eq!(runtime.frame.selection.windows().len(), 3);
        assert!(!runtime.frame.selection.windows().contains(upper_right));
        runtime.run_window_command(ViewCommand::DeleteOtherWindows);
        refit(&mut runtime);
        assert_eq!(runtime.frame.selection.windows().len(), 1);
        assert_eq!(runtime.frame.display.requested.width, 101);
    }

    #[test]
    fn shrink_to_buffer_uses_shared_visible_rows_and_keeps_point() {
        let fixture = Fixture::new("fit-buffer");
        fs::write(fixture.path("a.org"), "* Tiny\nTwo short rows.\n").unwrap();
        let mut runtime = session_with_minimum(&fixture, 101, 10);
        runtime.run_window_command(ViewCommand::SplitWindowBelow);
        refit(&mut runtime);
        let point = runtime.navigation.app.source_point().cloned();
        let before = runtime.frame.display.leaves[0].1.height;
        assert_eq!(
            runtime.run_window_command(ViewCommand::ShrinkWindowIfLargerThanBuffer),
            WindowChange::Refit
        );
        refit(&mut runtime);
        assert!(runtime.frame.display.leaves[0].1.height < before);
        assert_eq!(runtime.navigation.app.source_point(), point.as_ref());
        let fitted = runtime.frame.display.leaves.clone();
        runtime.run_window_command(ViewCommand::ShrinkWindowIfLargerThanBuffer);
        assert_eq!(
            runtime.frame.display.leaves, fitted,
            "fitting never enlarges a window"
        );
    }

    #[test]
    fn row_boundary_drag_preserves_focus_point_and_filename_input() {
        use crossterm::event::MouseButton::Left;
        let fixture = Fixture::new("row-drag");
        let mut runtime = session_with_minimum(&fixture, 101, 10);
        runtime.run_window_command(ViewCommand::SplitWindowBelow);
        refit(&mut runtime);
        let first = runtime.frame.selection.selected();
        let second = runtime.frame.selection.windows().next(first).unwrap();
        let point = runtime.navigation.app.source_point().cloned();
        let layout = draw_frame(&mut runtime, 101);
        runtime.frame.display.presented = layout;
        let row = layout.rects.modeline.y as u16;
        assert!(
            !runtime.divider_input(mouse(MouseEventKind::Down(Left), 1, row)),
            "filename keeps ordinary input"
        );
        assert!(runtime.divider_input(mouse(MouseEventKind::Down(Left), 95, row)));
        assert!(runtime.divider_input(mouse(MouseEventKind::Drag(Left), 95, row + 2)));
        assert!(runtime.apply_divider_drag());
        assert_eq!(runtime.frame.display.leaves[0].1.height, row as usize + 3);
        assert_eq!(runtime.frame.selection.selected(), first);
        assert_eq!(runtime.navigation.app.source_point(), point.as_ref());
        assert!(runtime.divider_input(mouse(MouseEventKind::Up(Left), 95, 1000)));
        assert!(runtime.frame.input.divider_drag.is_none());
        assert_eq!(
            runtime.frame.display.leaves[1].1.height,
            window::MIN_WINDOW_ROWS
        );
        refit(&mut runtime);
        assert!(runtime.select_window(second));
        refit(&mut runtime);
        let layout = draw_frame(&mut runtime, 101);
        runtime.frame.display.presented = layout;
        let upper = runtime
            .frame
            .display
            .others
            .iter()
            .find(|layout| layout.window == first)
            .unwrap();
        let row = upper.rects.modeline.y as u16;
        assert!(runtime.divider_input(mouse(MouseEventKind::Down(Left), 95, row)));
        runtime.divider_input(mouse(MouseEventKind::Up(Left), 95, row - 1));
        assert_eq!(
            runtime.frame.selection.selected(),
            second,
            "dragging another modeline does not select it"
        );
    }

    #[test]
    fn lower_source_subtree_keeps_side_by_side_bodies_inside_their_leaves() {
        let fixture = Fixture::new("lower-source-subtree");
        for width in [54, 101] {
            let mut runtime = session_with_minimum(&fixture, width, 10);
            runtime.run_window_command(ViewCommand::SplitWindowBelow);
            refit(&mut runtime);
            runtime.run_window_command(ViewCommand::OtherWindow);
            refit(&mut runtime);
            show_source(&mut runtime, &fixture, "nested.rs", width);
            refit(&mut runtime);
            runtime.run_window_command(ViewCommand::EnlargeWindow);
            refit(&mut runtime);
            runtime.run_window_command(ViewCommand::SplitWindowRight);
            refit(&mut runtime);
            assert_eq!(runtime.frame.display.leaves.len(), 3);
            let selected = runtime.frame.selection.selected();
            let peer = runtime.frame.selection.windows().next(selected).unwrap();
            wait_parked_source(&mut runtime, peer);
            let layout = runtime
                .frame
                .place_selected_layout(runtime.navigation.window().frame_layout());
            runtime.frame.display.canvas = Canvas::new(width, 30);
            runtime
                .navigation
                .source_view
                .as_mut()
                .unwrap()
                .draw_in(&mut runtime.frame.display.canvas, layout, Instant::now())
                .unwrap();
            runtime.draw_other_windows(layout).unwrap();
            let other = runtime
                .frame
                .display
                .others
                .iter()
                .find(|layout| layout.window == peer)
                .unwrap();
            assert!(other.rects.total.y > 0);
            assert!(other.rects.body.y >= other.rects.total.y);
            assert_eq!(other.rects.body.y, layout.rects.body.y);
            assert_eq!(other.rects.modeline.y, layout.rects.modeline.y);
            assert!(runtime
                .frame
                .display
                .canvas
                .row_text(other.rects.body.y)
                .contains("theme_probe"));
        }
    }

    #[test]
    fn outer_divider_continues_beside_a_row_split_subtree() {
        let fixture = Fixture::new("outer-divider");
        let mut runtime = session_with_minimum(&fixture, 101, 10);
        runtime.run_window_command(ViewCommand::SplitWindowRight);
        refit(&mut runtime);
        runtime.run_window_command(ViewCommand::SplitWindowBelow);
        refit(&mut runtime);
        let layout = draw_frame(&mut runtime, 101);
        runtime.frame.display.presented = layout;
        let lower = runtime.frame.display.leaves[1].1;
        assert_eq!(
            runtime
                .frame
                .display
                .canvas
                .row_text(lower.y + 2)
                .chars()
                .nth(50),
            Some('│')
        );
        assert_eq!(
            runtime
                .frame
                .display
                .canvas
                .row_text(layout.rects.modeline.y)
                .chars()
                .nth(50),
            Some('│')
        );
        assert_eq!(
            runtime.divider_at(50, layout.rects.modeline.y),
            Some(window::MouseTarget::VerticalLine(layout.window)),
            "the painted divider owns the modeline junction"
        );
    }

    #[test]
    fn upper_column_split_separates_modelines_and_stops_at_the_lower_window() {
        use super::super::current_line::cell_background;
        let fixture = Fixture::new("upper-modeline-divider");
        for width in [54, 101] {
            for nested in [false, true] {
                let mut runtime = session_with_minimum(&fixture, width, 10);
                runtime.run_window_command(ViewCommand::SplitWindowBelow);
                refit(&mut runtime);
                let first = runtime.frame.selection.selected();
                let lower = runtime.frame.selection.windows().next(first).unwrap();
                runtime.run_window_command(ViewCommand::SplitWindowRight);
                refit(&mut runtime);
                if nested {
                    runtime.run_window_command(ViewCommand::SplitWindowBelow);
                    refit(&mut runtime);
                }
                for hot in [false, true] {
                    runtime.frame.input.divider_hover =
                        hot.then_some(window::MouseTarget::VerticalLine(first));
                    let layout = draw_frame(&mut runtime, width);
                    runtime.frame.display.presented = layout;
                    let divider = runtime.frame.display.dividers[0];
                    let lower_rect = runtime
                        .frame
                        .display
                        .leaves
                        .iter()
                        .find(|(id, _)| *id == lower)
                        .unwrap()
                        .1;
                    assert_eq!(divider.y + divider.height, lower_rect.y);
                    let face = if hot {
                        &faces::VERTICAL_BORDER_HIGHLIGHT
                    } else {
                        &faces::VERTICAL_BORDER
                    };
                    let canvas = &runtime.frame.display.canvas;
                    for y in divider.y..divider.y + divider.height {
                        assert_eq!(canvas.row_text(y).chars().nth(divider.x), Some('│'));
                        assert_eq!(canvas.palette.rgb_of(canvas.row(y)[divider.x].fg), face.fg);
                    }
                    for placed in
                        std::iter::once(&layout).chain(runtime.frame.display.others.iter())
                    {
                        let modeline = placed.rects.modeline;
                        if placed.window == lower {
                            assert_eq!(modeline.width, width);
                            assert!(runtime.divider_at(divider.x, modeline.y).is_none());
                        } else if modeline.x < divider.x {
                            assert_eq!(modeline.x + modeline.width, divider.x);
                            assert_eq!(
                                runtime.divider_at(divider.x, modeline.y),
                                Some(window::MouseTarget::VerticalLine(placed.window))
                            );
                            assert_eq!(cell_background(canvas, modeline.y, divider.x), face.bg);
                            let band = if placed.active {
                                faces::MODELINE_BAR.bg
                            } else {
                                faces::MODELINE_INACTIVE.bg
                            };
                            assert_eq!(cell_background(canvas, modeline.y, divider.x - 1), band);
                        } else {
                            assert_eq!(modeline.x, divider.x + divider.width);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn nested_divider_composition_and_hit_routing_allocate_nothing_when_warm() {
        let fixture = Fixture::new("nested-paint");
        let mut runtime = session_with_minimum(&fixture, 101, 10);
        runtime.run_window_command(ViewCommand::SplitWindowBelow);
        refit(&mut runtime);
        let first = runtime.frame.selection.selected();
        let lower = runtime.frame.selection.windows().next(first).unwrap();
        runtime.run_window_command(ViewCommand::SplitWindowRight);
        refit(&mut runtime);
        assert!(runtime.select_window(lower));
        refit(&mut runtime);
        runtime.run_window_command(ViewCommand::SplitWindowRight);
        refit(&mut runtime);
        let draw = |runtime: &mut SessionRuntime| {
            runtime.lay_out_windows(ScreenSize {
                width: 101,
                height: 30,
            });
            let layout = runtime
                .frame
                .place_selected_layout(runtime.navigation.app.frame_layout());
            runtime.frame.display.canvas.begin_frame(101, 30);
            runtime
                .navigation
                .app
                .draw_in(&mut runtime.frame.display.canvas, layout)
                .unwrap();
            runtime.draw_other_windows(layout).unwrap();
            runtime.frame.display.presented = layout;
        };
        runtime.frame.display.canvas = Canvas::new(101, 30);
        for _ in 0..4 {
            draw(&mut runtime);
        }
        let upper = runtime.frame.display.leaves[0].1;
        let lower_rect = runtime.frame.display.leaves[2].1;
        assert_eq!(
            runtime.divider_at(50, 2),
            Some(window::MouseTarget::VerticalLine(first))
        );
        assert_eq!(
            runtime.divider_at(50, lower_rect.y + 1),
            Some(window::MouseTarget::VerticalLine(lower))
        );
        assert_eq!(
            runtime.divider_at(50, upper.height - 1),
            Some(window::MouseTarget::VerticalLine(first)),
            "the divider continues through the upper modeline"
        );
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..20 {
                draw(&mut runtime);
                assert_eq!(
                    runtime.divider_at(50, 2),
                    Some(window::MouseTarget::VerticalLine(first))
                );
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn warm_two_window_composition_does_not_allocate() {
        let fixture = Fixture::new("compose");
        let mut session = session(&fixture, 101);
        session.run_window_command(ViewCommand::SplitWindowRight);
        refit(&mut session);
        let layout = session
            .navigation
            .app
            .frame_layout()
            .placed(window::Placement {
                x: session.selected_column(),
                frame_width: 101,
            });
        let draw = |session: &mut SessionRuntime| {
            session.frame.display.canvas.begin_frame(101, 30);
            session
                .navigation
                .app
                .draw_in(&mut session.frame.display.canvas, layout)
                .unwrap();
            session.draw_other_windows(layout).unwrap();
        };
        session.frame.display.canvas = Canvas::new(101, 30);
        for _ in 0..3 {
            draw(&mut session);
        }
        let other = session.frame.display.others[0];
        assert!(!other.active);
        assert_eq!(other.rects.total.x, 51);
        assert_eq!(other.rects.modeline.y, layout.rects.modeline.y);
        assert!(session
            .frame
            .display
            .canvas
            .row_text(layout.rects.body.y)
            .contains('│'));
        let (_, allocations) = crate::alloc_count::count_allocations(|| draw(&mut session));
        assert_eq!(allocations, 0);
    }

    #[test]
    fn below_split_geometry_survives_short_frames_and_restores_both_windows() {
        let fixture = Fixture::new("below-short");
        let mut session = session_with_minimum(&fixture, 54, 10);
        assert_eq!(
            session.run_window_command(ViewCommand::SplitWindowBelow),
            WindowChange::Refit
        );
        refit(&mut session);
        let first = session.frame.selection.selected();
        let second = session.frame.selection.windows().next(first).unwrap();
        let layout = draw_frame(&mut session, 54);
        let other = session.frame.display.others[0];
        assert_eq!(layout.rects.total.x, other.rects.total.x);
        assert_eq!(layout.rects.modeline.y + 1, other.rects.total.y);
        assert_eq!(other.rects.modeline.y, 28);
        assert_eq!(layout.echo.y, 29);
        assert_eq!(layout.rects.body.width, 54);
        session.lay_out_windows(ScreenSize {
            width: 54,
            height: 6,
        });
        refit(&mut session);
        assert_eq!(session.frame.display.leaves.len(), 1);
        session.run_window_command(ViewCommand::OtherWindow);
        refit(&mut session);
        assert_eq!(session.frame.selection.selected(), second);
        assert_eq!(session.frame.display.leaves[0].0, second);
        session.lay_out_windows(ScreenSize {
            width: 54,
            height: 30,
        });
        refit(&mut session);
        let layout = draw_frame(&mut session, 54);
        assert_eq!(session.frame.display.leaves.len(), 2);
        assert!(layout.rects.total.y > 0);
        assert_eq!(layout.echo.y, 29);
        session.run_window_command(ViewCommand::DeleteOtherWindows);
        refit(&mut session);
        assert_eq!(session.frame.selection.selected(), second);
        assert_eq!(session.frame.display.leaves.len(), 1);
        let layout = draw_frame(&mut session, 54);
        assert_eq!(layout.rects.total.y, 0);
        assert_eq!(layout.echo.y, 29);
        let mut short = session_with_minimum(&fixture, 54, 10);
        short.lay_out_windows(ScreenSize {
            width: 54,
            height: 6,
        });
        short.run_window_command(ViewCommand::SplitWindowBelow);
        assert_eq!(echo(&short), "Window too short to split");
        assert_eq!(short.frame.selection.windows().len(), 1);
    }

    #[test]
    fn warm_below_split_layout_and_paint_do_not_allocate() {
        let fixture = Fixture::new("below-alloc");
        let mut session = session_with_minimum(&fixture, 54, 10);
        session.run_window_command(ViewCommand::SplitWindowBelow);
        refit(&mut session);
        session.frame.display.canvas = Canvas::new(54, 30);
        let draw = |session: &mut SessionRuntime| {
            session.lay_out_windows(ScreenSize {
                width: 54,
                height: 30,
            });
            let layout = session
                .frame
                .place_selected_layout(session.navigation.app.frame_layout());
            session.frame.display.canvas.begin_frame(54, 30);
            session
                .navigation
                .app
                .draw_in(&mut session.frame.display.canvas, layout)
                .unwrap();
            session.draw_other_windows(layout).unwrap();
        };
        for _ in 0..3 {
            draw(&mut session);
        }
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..10 {
                draw(&mut session);
            }
        });
        assert_eq!(allocations, 0);
    }

    /// Draws the selected window and the others, as the loop does.
    fn draw_frame(session: &mut SessionRuntime, width: usize) -> window::FrameLayout {
        let layout = session
            .frame
            .place_selected_layout(session.navigation.app.frame_layout());
        session.frame.display.canvas = Canvas::new(width, 30);
        session.frame.display.canvas.positions.buffer = session
            .navigation
            .displayed_identity
            .as_ref()
            .and_then(|identity| identity.runtime())
            .map(|runtime| runtime.buffer);
        session
            .navigation
            .app
            .draw_in(&mut session.frame.display.canvas, layout)
            .unwrap();
        session.draw_other_windows(layout).unwrap();
        layout
    }

    fn theme_test_file() -> faces::FacesFile {
        const TEXT: &str = r##"
[themes.blue]
org-level-1 = { fg = "#0000ff" }
syntax-theme = "Nord"

[themes.red]
org-level-1 = { fg = "#ff0000" }
syntax-theme = "gruvbox-dark"
"##;
        let (file, problems) = faces::parse_faces_file(TEXT);
        assert!(problems.is_empty(), "{problems:?}");
        file
    }

    fn activate_test_theme(
        session: &mut SessionRuntime,
        file: &faces::FacesFile,
        name: Option<&str>,
    ) {
        let stack = faces::ThemeStack {
            base: name.map(str::to_owned),
            overlays: Vec::new(),
        };
        faces::activate_stack(file, &stack);
        if let Some(source) = session.navigation.source_view.as_mut() {
            source.restyle();
        } else {
            session.navigation.app.restyle();
        }
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let changed = session.poll_other_window_geometry();
            session.poll_other_windows();
            assert!(
                Instant::now() < deadline,
                "parked theme projection did not settle"
            );
            if !session.other_window_geometry_pending() {
                break;
            }
            if !changed {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }

    fn painted_rgb(
        session: &SessionRuntime,
        layout: window::FrameLayout,
        needle: &str,
    ) -> Option<[u8; 3]> {
        for y in layout.rects.body.y..layout.rects.modeline.y {
            let x = layout.rects.body.x;
            let row = &session.frame.display.canvas.row(y)[x..x + layout.rects.body.width];
            let mut scratch = [0; 4];
            let mut text = String::new();
            for cell in row {
                if let Some(glyph) = session.frame.display.canvas.glyph(cell, &mut scratch) {
                    text.push_str(glyph);
                }
            }
            if let Some(byte) = text.find(needle) {
                let column = unicode_width::UnicodeWidthStr::width(&text[..byte]);
                let color = session.frame.display.canvas.palette.rgb_of(row[column].fg);
                return color;
            }
        }
        panic!("{needle:?} is not visible in window {:?}", layout.window);
    }

    fn painted_layout(
        session: &SessionRuntime,
        selected: window::FrameLayout,
        id: WindowId,
    ) -> window::FrameLayout {
        if selected.window == id {
            selected
        } else {
            *session
                .frame
                .display
                .others
                .iter()
                .find(|layout| layout.window == id)
                .expect("the parked window was painted")
        }
    }

    fn show_source(session: &mut SessionRuntime, fixture: &Fixture, file: &str, width: usize) {
        let path = fixture.path(file);
        fs::write(&path, "fn theme_probe() {\n    let value = true;\n}\n").unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: Some(1),
            search: None,
            column: None,
        };
        let mut source = SourceView::open(&link, width, 30).unwrap();
        source.wait_until(
            "theme test source viewport",
            SourceView::first_viewport_ready,
        );
        session.navigation.switch_buffer(
            (path, None),
            navigation::Buffer::Source(Box::new(source)),
            navigation::Leave::BACK,
        );
        session.lay_out_windows(ScreenSize { width, height: 30 });
    }

    fn wait_parked_source(session: &mut SessionRuntime, id: WindowId) {
        let reference = window::WindowRef {
            frame: session.frame.selection.id(),
            window: id,
        };
        let Some(navigation::Buffer::Source(source)) =
            session.navigation.parked_view_mut(reference)
        else {
            panic!("the parked window shows a source view")
        };
        source.wait_until("theme test source rows", SourceView::first_viewport_ready);
    }

    #[test]
    fn theme_changes_stage_parked_shared_and_independent_documents_without_losing_state() {
        let file = theme_test_file();
        for width in [100, 54] {
            let fixture = Fixture::new("split-theme-documents");
            let mut session = session_with_minimum(&fixture, width, 16);
            assert!(session.split_window_right());
            refit(&mut session);
            let left = session.frame.selection.selected();
            let right = session.frame.selection.windows().next(left).unwrap();
            let buffer = session.navigation.selected_id.unwrap();
            assert_eq!(
                session
                    .navigation
                    .parked_runtime(window::WindowRef {
                        frame: session.frame.selection.id(),
                        window: right,
                    })
                    .unwrap()
                    .buffer,
                buffer,
                "the initial split shares one document buffer"
            );
            let reference = window::WindowRef {
                frame: session.frame.selection.id(),
                window: right,
            };
            let peer_before = {
                let Some(navigation::Buffer::Document(peer)) =
                    session.navigation.parked_view_mut(reference)
                else {
                    panic!("the split document shares an Org buffer")
                };
                let first_heading = peer.app.outline[0].offset;
                peer.app.folded.insert(first_heading);
                peer.app.start_search(1);
                peer.app
                    .edit_search(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE));
                peer.app.wait_for_search_work();
                (
                    peer.app.cursor,
                    peer.app.folded.clone(),
                    peer.app.active_query().to_owned(),
                )
            };
            let initial_layout = draw_frame(&mut session, width);
            let initial_color = painted_rgb(&session, initial_layout, "Alpha");
            assert_eq!(
                initial_color,
                painted_rgb(
                    &session,
                    painted_layout(&session, initial_layout, right),
                    "Alpha",
                )
            );

            let before_point = session.navigation.app.cursor;
            let before_folds = session.navigation.app.folded.clone();
            activate_test_theme(&mut session, &file, Some("blue"));
            let preview_layout = draw_frame(&mut session, width);
            assert_eq!(session.frame.selection.selected(), left);
            assert_eq!(session.navigation.selected_id, Some(buffer));
            assert_eq!(session.navigation.app.cursor, before_point);
            assert_eq!(session.navigation.app.folded, before_folds);
            assert_eq!(
                painted_rgb(&session, preview_layout, "Alpha"),
                Some([0, 0, 255])
            );
            let peer = session
                .navigation
                .parked_view(window::WindowRef {
                    frame: session.frame.selection.id(),
                    window: right,
                })
                .unwrap();
            let navigation::Buffer::Document(peer) = peer else {
                panic!("the split document shares an Org buffer")
            };
            assert_eq!(
                peer.theme_stage_generation,
                Some(faces::generation()),
                "the parked document attempted this theme generation once"
            );
            assert_eq!(
                (
                    peer.app.cursor,
                    peer.app.folded.clone(),
                    peer.app.active_query().to_owned(),
                ),
                peer_before,
                "theme staging preserves the parked point, folds and query"
            );

            activate_test_theme(&mut session, &file, None);
            let cancel_layout = draw_frame(&mut session, width);
            let restored = painted_rgb(&session, cancel_layout, "Alpha");
            assert_ne!(restored, Some([0, 0, 255]));
            assert_eq!(
                painted_rgb(
                    &session,
                    painted_layout(&session, cancel_layout, right),
                    "Alpha",
                ),
                initial_color,
                "cancelling restores the parked document's original presentation"
            );

            // Replacing only the peer proves independent buffers receive an
            // accepted theme generation without moving either window.
            assert!(session.select_window(right));
            show(&mut session, &fixture, "b.org");
            assert!(session.select_window(left));
            refit(&mut session);
            let left_buffer = session.navigation.selected_id.unwrap();
            let right_buffer = session
                .navigation
                .parked_runtime(window::WindowRef {
                    frame: session.frame.selection.id(),
                    window: right,
                })
                .unwrap()
                .buffer;
            assert_ne!(left_buffer, right_buffer);
            activate_test_theme(&mut session, &file, Some("red"));
            let accepted_layout = draw_frame(&mut session, width);
            assert_eq!(session.frame.selection.selected(), left);
            assert_eq!(session.navigation.selected_id, Some(left_buffer));
            assert_eq!(
                painted_rgb(&session, accepted_layout, "Alpha"),
                Some([255, 0, 0])
            );
            let peer = session
                .navigation
                .parked_view(window::WindowRef {
                    frame: session.frame.selection.id(),
                    window: right,
                })
                .unwrap();
            let navigation::Buffer::Document(peer) = peer else {
                panic!("the independent peer keeps its document view")
            };
            assert_eq!(peer.theme_stage_generation, Some(faces::generation()));
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..32 {
                    assert!(!session.poll_other_window_geometry());
                }
            });
            assert_eq!(
                allocations, 0,
                "settled theme geometry polling is allocation-free"
            );
            faces::activate_stack(&file, &faces::ThemeStack::default());
        }
    }

    #[test]
    fn theme_preview_and_cancel_repaint_a_parked_source_beside_a_document() {
        let file = theme_test_file();
        for width in [100, 54] {
            let fixture = Fixture::new("split-theme-source");
            let mut session = session_with_minimum(&fixture, width, 16);
            assert!(session.split_window_right());
            refit(&mut session);
            let document_window = session.frame.selection.selected();
            let source_window = session
                .frame
                .selection
                .windows()
                .next(document_window)
                .unwrap();
            assert!(session.select_window(source_window));
            show_source(&mut session, &fixture, "theme.rs", width);
            let source_buffer = session.navigation.selected_id.unwrap();
            assert!(session.select_window(document_window));
            let source_state = match session.navigation.parked_view(window::WindowRef {
                frame: session.frame.selection.id(),
                window: source_window,
            }) {
                Some(navigation::Buffer::Source(source)) => source.view_state(),
                _ => panic!("the parked peer shows the source buffer"),
            };
            let baseline_layout = draw_frame(&mut session, width);
            let baseline = painted_rgb(
                &session,
                painted_layout(&session, baseline_layout, source_window),
                "fn theme_probe",
            );
            let org_baseline = painted_rgb(&session, baseline_layout, "Alpha");

            activate_test_theme(&mut session, &file, Some("blue"));
            let preview_layout = draw_frame(&mut session, width);
            assert_eq!(session.frame.selection.selected(), document_window);
            assert_eq!(
                painted_rgb(&session, preview_layout, "Alpha"),
                Some([0, 0, 255])
            );
            wait_parked_source(&mut session, source_window);
            let preview_layout = draw_frame(&mut session, width);
            let preview_source = painted_rgb(
                &session,
                painted_layout(&session, preview_layout, source_window),
                "fn theme_probe",
            );
            assert_ne!(
                preview_source, baseline,
                "the source syntax palette changed"
            );
            assert!(
                preview_source.is_some(),
                "the selected syntax theme paints RGB"
            );
            assert_eq!(
                session
                    .navigation
                    .parked_runtime(window::WindowRef {
                        frame: session.frame.selection.id(),
                        window: source_window,
                    })
                    .unwrap()
                    .buffer,
                source_buffer
            );
            assert_eq!(
                session
                    .navigation
                    .parked_view(window::WindowRef {
                        frame: session.frame.selection.id(),
                        window: source_window,
                    })
                    .and_then(|view| match view {
                        navigation::Buffer::Source(source) => Some(source.view_state()),
                        _ => None,
                    }),
                Some(source_state),
                "theme restyling keeps the parked source point, viewport, folds and zoom",
            );

            // Restoring the origin stack models cancelling the picker. The
            // same retained source rows return to their original syntax face.
            activate_test_theme(&mut session, &file, None);
            wait_parked_source(&mut session, source_window);
            let cancel_layout = draw_frame(&mut session, width);
            assert_eq!(
                painted_rgb(
                    &session,
                    painted_layout(&session, cancel_layout, source_window),
                    "fn theme_probe",
                ),
                baseline
            );
            assert_eq!(painted_rgb(&session, cancel_layout, "Alpha"), org_baseline);
            assert!(
                !session.hold_visible_window_frame(Instant::now()),
                "selected and parked rows are ready after theme cancellation"
            );
            assert_eq!(session.frame.display.styling_hold_since, None);
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..32 {
                    assert!(!session.hold_visible_window_frame(Instant::now()));
                }
            });
            assert_eq!(
                allocations, 0,
                "warm aggregate visible-row checks allocate nothing"
            );
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..32 {
                    assert!(!session.poll_other_window_geometry());
                }
            });
            assert_eq!(
                allocations, 0,
                "settled source theme polling is allocation-free"
            );
            faces::activate_stack(&file, &faces::ThemeStack::default());
        }
    }

    #[test]
    fn inactive_filename_open_keeps_the_previous_selected_window_attached() {
        let fixture = Fixture::new("inactive-filename-peer");
        let mut session = session(&fixture, 101);
        let left = session.frame.selection.selected();
        assert!(session.split_window_right());
        refit(&mut session);
        let right = session.frame.selection.windows().next(left).unwrap();
        assert!(session.select_window(right));
        refit(&mut session);
        let layout = draw_frame(&mut session, 101);
        let inactive = session
            .frame
            .display
            .others
            .iter()
            .find(|other| other.window == left)
            .copied()
            .unwrap();
        assert_eq!(inactive.rects.modeline.y, layout.rects.modeline.y);
        let press = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: (inactive.rects.modeline.x + 4) as u16,
            row: inactive.rects.modeline.y as u16,
            modifiers: KeyModifiers::NONE,
        };
        assert!(matches!(
            session.other_window_input(press),
            OtherWindowInput::Selected
        ));
        assert_eq!(session.frame.selection.selected(), left);
        assert!(session
            .navigation
            .parked_runtime(session.reference(right))
            .is_some());

        // The focus transition presents before the accepted press is replayed.
        refit(&mut session);
        draw_frame(&mut session, 101);
        assert!(session
            .frame
            .display
            .others
            .iter()
            .any(|other| other.window == right));
        assert!(matches!(
            session.frame.input.replay_after_present.take(),
            Some(ReplayAfterPresent::Press(Event::Mouse(replayed))) if replayed == press
        ));

        let mut pending_entries = None;
        let mut pending_visit = None;
        let size = session.frame.display.requested;
        super::super::run_major_mode_command(
            &mut session.navigation,
            &crate::mode::DIRECTORY_MODE,
            size,
            &mut pending_entries,
            &mut pending_visit,
        );
        let due = Instant::now() + Duration::from_secs(3);
        loop {
            if entry_view::Opening::poll_or_cancel(
                &mut pending_entries,
                &mut session.navigation,
                false,
            ) {
                break;
            }
            assert!(Instant::now() < due, "directory opening did not complete");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(session.navigation.app.entries.is_some());
        assert!(session
            .navigation
            .parked_runtime(session.reference(right))
            .is_some());
        refit(&mut session);
        draw_frame(&mut session, 101);
        assert!(session
            .frame
            .display
            .others
            .iter()
            .any(|other| other.window == right));
        assert!(session.select_window(right));
        assert_eq!(session.navigation.current_path, fixture.path("a.org"));
    }

    #[test]
    fn only_the_unselected_window_body_and_tree_take_the_dim_background() {
        use super::super::current_line::cell_background;
        let fixture = Fixture::new("dim");
        let width = 210;
        faces::activate_auto_dim("#0c0c0c");
        let mut session = session(&fixture, width);
        let dim = faces::AUTO_DIM.bg;
        assert!(dim.is_some());
        // One window never dims.
        let layout = draw_frame(&mut session, width);
        let canvas = &session.frame.display.canvas;
        for y in 0..30 {
            for x in 0..width {
                assert_ne!(cell_background(canvas, y, x), dim, "one window: {x},{y}");
            }
        }
        assert!(layout.active);
        session.run_window_command(ViewCommand::SplitWindowRight);
        refit(&mut session);
        for tree in [false, true] {
            if tree {
                // Summon the tree in both windows.
                for _ in 0..2 {
                    window::companion_command(
                        companion_view(&mut session.navigation),
                        ViewCommand::ToggleTree,
                    );
                    session.run_window_command(ViewCommand::OtherWindow);
                    refit(&mut session);
                }
            }
            for _ in 0..2 {
                let layout = draw_frame(&mut session, width);
                let other = session.frame.display.others[0];
                let canvas = &session.frame.display.canvas;
                let inactive_line = faces::SELECTED_LINE_INACTIVE.bg;
                // Every body cell of the other window, blank or not, its tree
                // and the border beside it, is dim; its current line and the
                // tree's selected row keep the inactive current-line face.
                let tree_left = other.companion.map(|tree| tree.body.x);
                assert_eq!(tree_left.is_some(), tree);
                let mut dimmed = 0;
                let mut tree_line = 0;
                let tree_body = other.companion.map(|tree| tree.body);
                for y in other.rects.body.y..other.rects.body.y + other.rects.body.height {
                    // The tree keeps its own header row where the contents,
                    // at the top of the file, have none.
                    let left = tree_body
                        .filter(|body| y >= body.y && y < body.y + body.height)
                        .map_or(other.rects.body.x, |body| body.x);
                    for x in left..other.rects.body.x + other.rects.body.width {
                        let background = cell_background(canvas, y, x);
                        if background != dim {
                            tree_line += usize::from(x < other.rects.body.x);
                            assert_eq!(
                                background,
                                inactive_line,
                                "{x},{y}: {}",
                                canvas.row_text(y)
                            );
                        } else {
                            dimmed += 1;
                        }
                    }
                }
                assert!(dimmed > other.rects.body.width * (other.rects.body.height - 1));
                assert_eq!(tree_line > 0, tree, "the other tree's selected row");
                // The selected window's tree keeps the active face.
                if let Some(body) = layout.companion.map(|tree| tree.body) {
                    assert!((body.y..body.y + body.height).any(|y| {
                        cell_background(canvas, y, body.x) == faces::SELECTED_LINE.bg
                    }));
                }
                // Its header (absent at the top of the file) and modeline keep
                // their bands.
                let header = (other.rects.header.height > 0).then_some(other.rects.header.y);
                for y in header.into_iter().chain([other.rects.modeline.y]) {
                    assert_ne!(cell_background(canvas, y, other.rects.body.x + 1), dim);
                }
                // The selected window shows nothing dim, header to modeline,
                // tree included.
                let left = layout
                    .companion
                    .map_or(layout.rects.total.x, |tree| tree.total.x);
                for y in layout.rects.total.y..=layout.rects.modeline.y {
                    for x in left..layout.rects.total.x + layout.rects.total.width {
                        assert_ne!(cell_background(canvas, y, x), dim, "selected: {x},{y}");
                    }
                }
                session.run_window_command(ViewCommand::OtherWindow);
                refit(&mut session);
            }
        }
        // A warm frame lays the dim background over both trees' windows
        // without allocating.
        let layout = draw_frame(&mut session, width);
        let draw = |session: &mut SessionRuntime| {
            session.frame.display.canvas.begin_frame(width, 30);
            session
                .navigation
                .app
                .draw_in(&mut session.frame.display.canvas, layout)
                .unwrap();
            session.draw_other_windows(layout).unwrap();
        };
        for _ in 0..3 {
            draw(&mut session);
        }
        let (_, allocations) = crate::alloc_count::count_allocations(|| draw(&mut session));
        assert_eq!(allocations, 0);
        let tree = session.frame.display.others[0].companion.unwrap().body;
        assert_eq!(
            cell_background(&session.frame.display.canvas, tree.y + 4, tree.x + 2),
            dim
        );
    }

    #[test]
    fn modeline_bands_stay_inside_windows_and_headers_keep_their_background() {
        use super::super::current_line::cell_background;
        let fixture = Fixture::new("band");
        let width = 210;
        let mut session = session(&fixture, width);
        // Away from the top of the file, where both windows show a header.
        motion::PointMotion::point_to_row(&mut session.navigation.app, 40);
        session.navigation.app.top = 30;
        session.run_window_command(ViewCommand::SplitWindowRight);
        refit(&mut session);
        let divider = session.frame.display.dividers[0].x;
        let band = |active: bool| {
            if active {
                faces::MODELINE_BAR.bg
            } else {
                faces::MODELINE_INACTIVE.bg
            }
        };
        assert_ne!(band(true), band(false));
        for tree in [false, true] {
            for _ in 0..2 {
                if tree
                    && !companion_view(&mut session.navigation)
                        .companion()
                        .is_some_and(|companion| companion.shown)
                {
                    window::companion_command(
                        companion_view(&mut session.navigation),
                        ViewCommand::ToggleTree,
                    );
                }
                let layout = draw_frame(&mut session, width);
                assert_eq!(layout.companion.is_some(), tree);
                let left_active = session.selected_column() == 0;
                let canvas = &session.frame.display.canvas;
                let row = layout.rects.modeline.y;
                for column in 0..width {
                    if column == divider {
                        assert_eq!(canvas.row_text(row).chars().nth(column), Some('│'));
                        assert_eq!(
                            cell_background(canvas, row, column),
                            faces::VERTICAL_BORDER.bg
                        );
                        continue;
                    }
                    let left = column <= divider;
                    assert_eq!(
                        cell_background(canvas, row, column),
                        band(left == left_active),
                        "column {column}, tree {tree}, left active {left_active}: {}",
                        canvas.row_text(row)
                    );
                }
                // The header band runs the same way, through the divider and
                // any tree border, whichever window is selected.
                let row = layout.rects.header.y;
                for column in 0..width {
                    assert_eq!(
                        cell_background(canvas, row, column),
                        faces::HEADER.bg,
                        "header column {column}, tree {tree}: {}",
                        canvas.row_text(row)
                    );
                }
                session.run_window_command(ViewCommand::OtherWindow);
                refit(&mut session);
            }
        }
    }

    #[test]
    fn frames_keep_prefix_echo_and_presented_geometry_independent() {
        let mut desktop = frame(3, 100);
        let mut phone = frame(4, 54);
        for frame in [&mut desktop, &mut phone] {
            assert_eq!(
                frame
                    .input
                    .keymap
                    .feed(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)),
                KeyResolution::Prefix
            );
            frame.input.which_key_due = Some(Instant::now());
            frame.input.which_key_visible = true;
        }
        desktop.echo.line.push_str("desktop message");
        phone.echo.line.push_str("phone message");
        for frame in [&mut desktop, &mut phone] {
            let echo = frame.display.presented.echo;
            frame
                .display
                .canvas
                .text(echo.y, echo.x, &frame.echo.line, echo.width);
            assert!(frame.selection.owns(frame.display.presented));
        }
        assert!(!desktop.selection.owns(phone.display.presented));
        assert!(select_input_window(
            &mut desktop.selection,
            window::MouseTarget::Companion(WindowId::FIRST),
            &mut desktop.input.keymap,
            &mut desktop.input.which_key_due,
            &mut desktop.input.which_key_visible
        ));
        assert!(desktop.input.keymap.which_key_choices().is_none());
        assert!(desktop.input.which_key_due.is_none());
        assert!(phone.input.keymap.which_key_choices().is_some());
        assert!(phone.input.which_key_due.is_some());
        assert!(phone.input.which_key_visible);
        desktop.echo.line.clear();
        desktop.display.requested.width = 40;
        assert_eq!(
            desktop.display.presented.rects.total.width, 100,
            "requested resize is not a presentation"
        );
        assert_eq!(phone.display.presented.rects.total.width, 54);
        assert_eq!(phone.echo.line, "phone message");
        assert!(phone
            .display
            .canvas
            .row_text(phone.display.presented.echo.y)
            .starts_with("phone message"));
        assert!(
            desktop
                .display
                .canvas
                .row_text(desktop.display.presented.echo.y)
                .starts_with("desktop message"),
            "composed echo changes only when repainted"
        );
    }

    include!("tests/cursor_publication.rs");
    include!("tests/frame_present.rs");
    include!("tests/input_order.rs");
}
