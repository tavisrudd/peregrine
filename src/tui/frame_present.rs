//! Complete-frame drawing, presentation and producer-witness publication.
//! The runner retains pacing, readiness and navigation effects after success.
use super::presenter::FrameOutput;
use super::{
    bootstrap::DeferredExtras, buffer, entry_pointer, frame_echo, frame_report, frame_state,
    header_line, key_input, navigation, window, MessageLog, Navigation, Overlay, ScreenSize,
    SourceView,
};
use std::{io, path::Path, time::Instant};

/// Existing owners lent for one frame; no session, worker registry or input
/// dispatch callback is admitted at this boundary.
pub(super) struct PresentFacets<'a> {
    pub navigation: &'a mut Navigation,
    pub frame: &'a mut frame_state::FrameRuntime,
    pub messages: &'a mut MessageLog,
}

pub(super) struct StartupAdmission<'a, 'files> {
    pub extras: &'a mut DeferredExtras<'files>,
    pub path: &'a Path,
}

pub(super) struct PresentedOutcome {
    pub link: Option<buffer::SelectedLink>,
    pub flushed_at: Instant,
    pub startup_buffers: Option<navigation::StartupBuffers>,
}

use super::interaction_input::CursorPublication;

#[derive(Default)]
pub(super) enum CursorPublicationState {
    #[default]
    None,
    Available(CursorPublication),
    Admitted(CursorPublication),
    Published,
}
impl CursorPublicationState {
    /// Only real input/controller ingress may issue fresh cursor authority.
    pub(super) fn fresh_input(&mut self, permit: CursorPublication) {
        if !matches!(self, Self::Admitted(_)) {
            *self = Self::Available(permit);
        }
    }
    pub(super) fn take_admitted(&mut self) -> Option<CursorPublication> {
        if matches!(self, Self::Admitted(_)) {
            let Self::Admitted(permit) = std::mem::take(self) else {
                unreachable!()
            };
            Some(permit)
        } else {
            None
        }
    }
    /// Resolution activates already-issued authority; replay cannot mint it.
    pub(super) fn activate(&mut self) {
        if matches!(self, Self::Available(_)) {
            let Self::Available(permit) = std::mem::take(self) else {
                unreachable!()
            };
            *self = Self::Admitted(permit);
        }
    }
    /// Explicit cancellation retires unfinished cursor authority; restoring the
    /// existing point belongs to the cancellation's independent update.
    pub(super) fn cancel_cursor(&mut self) {
        if matches!(self, Self::Admitted(_)) {
            *self = Self::None;
        } else {
            self.independent();
        }
    }
    /// Ordinary input and background rendering never need cursor authority.
    /// Retire consumed admission bookkeeping without disturbing pending work.
    pub(super) fn independent(&mut self) {
        if matches!(self, Self::Published) {
            *self = Self::None;
        }
    }
}

/// Every terminal publication states its cause. Cursor authority is consumed
/// by value; private composition and continuation cannot manufacture it.
enum PublicationCause {
    Independent,
    Cursor(CursorPublication),
}

/// Reused frame metadata. The runner owns this storage across loop passes;
/// draft admission transports a borrow instead of copying its layout.
/// The slot may still hold the previous frame. A new Draft must only be built
/// after composition has overwritten it for the current frame; Some alone is
/// never evidence that a new frame has been composed.
#[derive(Default)]
pub(super) struct FrameScratch(Option<FrameData>);

impl AsRef<FrameScratch> for FrameScratch {
    fn as_ref(&self) -> &Self {
        self
    }
}
impl AsMut<FrameScratch> for FrameScratch {
    fn as_mut(&mut self) -> &mut Self {
        self
    }
}

pub(super) struct FrameData {
    pub layout: window::FrameLayout,
    frame_started: Instant,
    writing: Instant,
}

struct Composing;
pub(super) struct Ready;
pub(super) struct Draft<Stage = Ready, Storage = FrameScratch> {
    storage: Storage,
    cause: PublicationCause,
    stage: std::marker::PhantomData<Stage>,
}
impl<Stage, Storage: AsRef<FrameScratch>> std::ops::Deref for Draft<Stage, Storage> {
    type Target = FrameData;

    fn deref(&self) -> &FrameData {
        self.storage
            .as_ref()
            .0
            .as_ref()
            .expect("composed frame metadata")
    }
}
impl<Storage> Draft<Composing, Storage> {
    fn ready(self, cause: PublicationCause) -> Draft<Ready, Storage> {
        Draft {
            storage: self.storage,
            cause,
            stage: std::marker::PhantomData,
        }
    }
}

/// Compose keyboard continuation privately. Work beyond this small turn budget
/// yields to the input loop without publishing a viewport with unfinished point.
// Keep composition temporaries out of the event loop's persistent frame.
#[inline(never)]
pub(super) fn prepare<Storage: AsRef<FrameScratch> + AsMut<FrameScratch>>(
    runtime: &mut frame_state::SessionRuntime,
    ghosting: bool,
    menu_active: bool,
    mut storage: Storage,
) -> io::Result<Option<Draft<Ready, Storage>>> {
    let scratch = storage.as_mut();
    if matches!(
        runtime.frame.input.cursor_publication,
        CursorPublicationState::Admitted(_)
    ) && runtime.navigation.stage_wait.is_some()
    {
        return Ok(None);
    }
    let started = Instant::now();
    // Whether this call replayed a cursor motion. The event loop observes link
    // selection before frame admission, so a point installed by the replay
    // below is unseen until it is observed here.
    let mut replayed = false;
    for _ in 0..4 {
        // Cursor replay can install its final point inside this loop. Observe
        // selection only after it settles, before any publishable composition.
        // Inspection loading is follow-up work, so point can publish first.
        // The shared preview readiness policy below still protects any refit
        // of an already shown provider from an incomplete frame.
        if runtime.frame.input.pending_cursor.is_none() && runtime.navigation.source_view.is_none()
        {
            let covered = !runtime.frame.input.overlay.is_none();
            let desktop =
                !window::ResponsivePolicy::phone_width(runtime.frame.display.surface.width);
            let followed = runtime.navigation.app.follow_action_point(covered, desktop);
            if followed | std::mem::take(&mut replayed) {
                runtime
                    .navigation
                    .app
                    .poll_link_preview(covered, runtime.frame.display.frame_rate.interval());
            }
        }
        compose(
            PresentFacets {
                navigation: &mut runtime.navigation,
                frame: &mut runtime.frame,
                messages: &mut runtime.messages,
            },
            ghosting,
            menu_active,
            scratch,
        )?;
        if runtime.frame.input.pending_cursor.is_none() {
            // Continuation can demand new projection or syntax after the loop's
            // earlier admission check. Keep the accepted whole image until the
            // same shared visible-window owners permit publication again.
            if !ghosting
                && (runtime.navigation.window().geometry_pending()
                    || runtime.other_window_geometry_pending()
                    || runtime.hold_visible_window_frame(Instant::now()))
            {
                return Ok(None);
            }
            scratch
                .0
                .as_mut()
                .expect("composed frame metadata")
                .frame_started = started;
            let cause = match std::mem::take(&mut runtime.frame.input.cursor_publication) {
                CursorPublicationState::None | CursorPublicationState::Available(_) => {
                    PublicationCause::Independent
                }
                CursorPublicationState::Admitted(permit) => {
                    runtime.frame.input.cursor_publication = CursorPublicationState::Published;
                    PublicationCause::Cursor(permit)
                }
                CursorPublicationState::Published => PublicationCause::Independent,
            };
            let draft = Draft::<Composing, Storage> {
                storage,
                cause: PublicationCause::Independent,
                stage: std::marker::PhantomData,
            };
            return Ok(Some(draft.ready(cause)));
        }
        if !super::cursor_dispatch::resume_composed(
            runtime,
            scratch.0.as_ref().expect("composed frame metadata").layout,
        ) {
            break;
        }
        replayed = true;
    }
    Ok(None)
}

/// Single-draft test adapter. The real loop lends its persistent storage to
/// the same preparation implementation; tests may own one draft's scratch.
#[cfg(test)]
pub(super) fn prepare_owned(
    runtime: &mut frame_state::SessionRuntime,
    ghosting: bool,
    menu_active: bool,
) -> io::Result<Option<Draft>> {
    prepare(runtime, ghosting, menu_active, FrameScratch::default())
}

#[cfg(test)]
pub(super) fn present(
    facets: PresentFacets<'_>,
    output: &mut impl FrameOutput,
    ghosting: bool,
    menu_active: bool,
    startup: Option<StartupAdmission<'_, '_>>,
) -> io::Result<PresentedOutcome> {
    let PresentFacets {
        navigation,
        frame,
        messages,
    } = facets;
    let mut scratch = FrameScratch::default();
    compose(
        PresentFacets {
            navigation,
            frame,
            messages,
        },
        ghosting,
        menu_active,
        &mut scratch,
    )?;
    let draft = Draft::<Composing> {
        storage: scratch,
        cause: PublicationCause::Independent,
        stage: std::marker::PhantomData,
    };
    publish(
        PresentFacets {
            navigation,
            frame,
            messages,
        },
        output,
        draft.ready(PublicationCause::Independent),
        startup,
    )
}

/// Compose one frame. The selected window may keep its presented body rows
/// (C755); a frame whose window changed its paint while drawing is composed
/// again in full, so kept rows never mix two states.
fn compose(
    facets: PresentFacets<'_>,
    ghosting: bool,
    menu_active: bool,
    scratch: &mut FrameScratch,
) -> io::Result<()> {
    let PresentFacets {
        navigation,
        frame,
        messages,
    } = facets;
    compose_once(
        PresentFacets {
            navigation,
            frame,
            messages,
        },
        ghosting,
        menu_active,
        true,
        scratch,
    )?;
    let unplanned = frame.display.canvas.finish_body_plan();
    if !unplanned && !frame.display.canvas.kept_body_broken() {
        return Ok(());
    }
    // This rejected pass may have installed a projection and adjusted point.
    // Its repair must refresh echo position and the header's cadence against
    // that new state. Both updates are idempotent when input is unchanged.
    // Each attempt also needs its Composite/Task boundaries: suppressing the
    // repair's phases would charge its canvas work to Task and hide the retry.
    // Only the repaired draft is published; these are not two output frames.
    compose_once(
        PresentFacets {
            navigation,
            frame,
            messages,
        },
        ghosting,
        menu_active,
        false,
        scratch,
    )
}

fn compose_once(
    facets: PresentFacets<'_>,
    ghosting: bool,
    menu_active: bool,
    keep_body: bool,
    scratch: &mut FrameScratch,
) -> io::Result<()> {
    // Anchor cadence before canvas work and transport, so their elapsed time
    // belongs to this interval rather than delaying the next one again.
    let frame_started = Instant::now();
    let PresentFacets {
        navigation,
        frame,
        messages: _,
    } = facets;
    #[cfg(test)]
    {
        frame.display.canvas.composition_passes += 1;
    }
    frame
        .input
        .interaction_timing
        .phase(crate::event_trace::Phase::Composite, frame_started);
    frame.echo.refresh_position(navigation, menu_active);
    // Build a complete frame before touching the terminal, then
    // paint only changed body rows. Fixed rows remain intact.
    let ScreenSize {
        width: screen_width,
        height: screen_height,
    } = frame.display.surface;
    let mut layout = frame.place_selected_layout(navigation.window().frame_layout());
    if let Overlay::Zoxide(menu) = &frame.input.overlay {
        layout = menu.layout(frame.display.surface);
    }
    layout.prefix_menu = frame.display.prefix_menu.refresh(
        &frame.input.keymap,
        window::WindowRef {
            frame: layout.frame,
            window: layout.window,
        },
        frame.display.surface,
        layout.echo.y,
        frame.input.which_key_visible
            && frame.input.overlay.is_none()
            && layout.panel.prompt.height == 0
            && layout.panel.candidates.height == 0
            && navigation.window().minibuffer_prompt().is_none(),
    );
    let previewing = frame.input.overlay.preview_mut().is_some();
    let may_keep = keep_body
        && !ghosting
        && (matches!(
            frame.input.overlay,
            Overlay::None
                | Overlay::CommandPalette(_)
                | Overlay::Choice(_)
                | Overlay::TextPrompt(_)
        ) || previewing)
        && layout.prefix_menu.is_none();
    if matches!(
        frame.input.overlay,
        Overlay::FileInfo(_) | Overlay::Zoxide(_)
    ) {
        frame.hide_other_windows();
    } else {
        frame.plan_other_windows(navigation, layout);
    }
    frame.display.canvas.plan_layout(
        layout,
        &frame.display.leaves,
        &frame.display.others,
        &frame.display.dividers,
    );
    if may_keep {
        let presented = frame.display.presenter.keeps_image(&frame.display.canvas);
        frame
            .display
            .canvas
            .begin_retained_frame(screen_width, screen_height, layout, presented);
    } else {
        frame
            .display
            .canvas
            .begin_frame(screen_width, screen_height);
    }
    frame.display.canvas.hot_line = frame
        .input
        .divider_drag
        .map(|drag| drag.line)
        .or(frame.input.divider_hover);
    if ghosting {
        // Ghost rows are not the window's projection: a click
        // waits for the real rows.
        frame.display.canvas.positions.buffer = None;
    } else if !menu_active {
        frame.display.canvas.positions.buffer = navigation
            .displayed_identity
            .as_ref()
            .and_then(|identity| identity.runtime())
            .map(|runtime| runtime.buffer);
    }
    // Only the selected window and the frame rows it does not cover are
    // drawn over its body when no overlay, menu or ghost frame is up.
    if may_keep {
        let presented = frame.display.presenter.keeps_image(&frame.display.canvas);
        frame.display.canvas.permit_kept_body(presented);
    }
    if let Overlay::FileInfo(info) = &mut frame.input.overlay {
        // The page covers every window.
        frame
            .display
            .canvas
            .copy_from(info.cached_canvas(screen_width, screen_height)?);
    } else if let Overlay::Zoxide(menu) = &mut frame.input.overlay {
        menu.draw(&mut frame.display.canvas, layout)?;
        if let Some(identity) = navigation
            .displayed_identity
            .as_ref()
            .and_then(|identity| identity.runtime())
        {
            entry_pointer::stage_window(menu.entries_mut(), identity, layout);
        }
    } else {
        let mut layout = layout;
        layout.input_active = frame.input.overlay.is_none();
        let fast_until = navigation.pace.fast_until(header_line::FAST_SCROLL_GAP);
        navigation.header_mut().note_pace(fast_until);
        // A picker's preview highlights its search in the window.
        frame.display.canvas.source_search = frame
            .input
            .overlay
            .preview_mut()
            .and_then(|preview| preview.window_highlights());
        let drawn = if let Some(view) = navigation.source_view.as_mut() {
            view.draw_in(&mut frame.display.canvas, layout, Instant::now())
        } else {
            navigation.app.draw_in(&mut frame.display.canvas, layout)
        };
        frame.display.canvas.source_search = None;
        drawn?;
        frame.draw_planned_other_windows(navigation, layout)?;
        frame
            .input
            .overlay
            .draw(&mut frame.display.canvas, frame.display.surface, layout)?;
    }
    frame.display.prefix_menu.paint(&mut frame.display.canvas);
    let overlay_echo = match &frame.input.overlay {
        Overlay::FilePicker(picker) => frame_echo::OverlayEcho::Picker(picker.echo()),
        Overlay::Zoxide(menu) => frame_echo::OverlayEcho::Picker(menu.error()),
        Overlay::Xref(picker) => {
            frame_echo::OverlayEcho::Picker(picker.echo().or(picker.preview.error.as_deref()))
        }
        Overlay::MarkPicker(picker) => {
            frame_echo::OverlayEcho::Picker(picker.preview.error.as_deref())
        }
        Overlay::CommandPalette(_) | Overlay::Choice(_) => frame_echo::OverlayEcho::Picker(None),
        Overlay::Confirm(_) | Overlay::TextPrompt(_) => frame_echo::OverlayEcho::Exclusive(None),
        Overlay::None | Overlay::FileInfo(_) => frame_echo::OverlayEcho::Ordinary,
    };
    let prompt = match &frame.input.overlay {
        Overlay::Zoxide(menu) => menu.minibuffer_prompt(),
        Overlay::None => navigation.window().minibuffer_prompt(),
        _ => None,
    };
    let other_hover = frame_state::other_hover_echo(navigation, frame);
    let hover_echo = if frame.hover_title.needs_poll() {
        let target = super::hover_title::target(navigation, frame);
        frame.hover_title.echo(target, layout.echo.width)
    } else {
        None
    };
    let sources = frame_echo::EchoSources {
        overlay: overlay_echo,
        other_hover,
        source: navigation
            .source_view
            .as_ref()
            .and_then(SourceView::echo_message),
        document: navigation.app.echo_message.as_deref(),
        point_information: frame
            .point_information
            .echo(super::point_information::target(navigation)),
        overlay_menu_active: menu_active,
    }
    .with_hover(hover_echo);
    let prompt = frame_echo::PromptDisplay {
        prompt,
        fallback_notice: navigation.window().minibuffer_notice(),
        prefix_footer: frame.display.prefix_menu.footer(),
    };
    frame.echo.paint(
        &mut frame.display.canvas,
        layout.echo,
        Instant::now(),
        sources,
        prompt,
    );
    let writing = Instant::now();
    // Covered entry rows cannot authorize a later click after the
    // overlay closes but before the directory is painted again.
    if frame.input.overlay.is_none() {
        entry_pointer::stage(navigation, layout);
        if let Some(owner) = navigation
            .displayed_identity
            .as_ref()
            .and_then(|identity| identity.runtime())
            .map(|runtime| runtime.buffer)
        {
            navigation.window_mut().stage_auxiliary_paint(owner, layout);
        }
        frame.stage_other_entry_rows(navigation);
    }
    if let Some(preview) = frame.input.overlay.preview_mut() {
        preview.stage_window_paint(navigation, layout);
    }
    // Cursor resolution and an asynchronous yield are task work, not canvas
    // composition. A later private pass opens its own Composite interval.
    frame
        .input
        .interaction_timing
        .phase(crate::event_trace::Phase::Task, Instant::now());
    scratch.0 = Some(FrameData {
        layout,
        frame_started,
        writing,
    });
    Ok(())
}

/// Check the last presented frame (C755): compose the same state again,
/// repainting every row, and assert the terminal image, cluster rows, cursor
/// and accepted cell proofs equal that full repaint. A frame that kept body
/// rows therefore shows exactly what a full repaint would.
#[cfg(test)]
pub(super) fn verify_presented(
    runtime: &mut frame_state::SessionRuntime,
    context: &str,
) -> io::Result<()> {
    let presented = runtime
        .frame
        .display
        .presenter
        .presented_image(&runtime.frame.display.canvas);
    let menu_active = runtime.frame.input.overlay.is_menu();
    compose_once(
        PresentFacets {
            navigation: &mut runtime.navigation,
            frame: &mut runtime.frame,
            messages: &mut runtime.messages,
        },
        false,
        menu_active,
        false,
        &mut FrameScratch::default(),
    )?;
    runtime
        .frame
        .display
        .canvas
        .assert_image(&presented, context);
    // This test-only full composition has just proved the surface equals the
    // accepted terminal image; let the next ordinary frame retain it.
    runtime.frame.display.canvas.verified_surface();
    Ok(())
}

/// One publication route for the existing selected, overlay and parked owners.
/// Failure and coverage discard proofs without completing a pending preview.
fn commit_preview_paints(
    navigation: &mut Navigation,
    frame: &mut frame_state::FrameRuntime,
    serial: Option<u64>,
    at: Option<Instant>,
) {
    if let Some(preview) = frame.input.overlay.preview_mut() {
        preview.commit_paint_at(serial, at);
    }
    let uncovered = frame.input.overlay.is_none();
    let host_serial = uncovered.then_some(serial).flatten();
    let host_at = uncovered.then_some(at).flatten();
    if let Some(entries) = &mut navigation.app.entries {
        entries.commit_preview_paint_at(host_serial, host_at);
    }
    if let Overlay::Zoxide(menu) = &mut frame.input.overlay {
        entry_pointer::commit_window(menu.entries_mut(), serial);
        menu.entries_mut().commit_preview_paint_at(serial, at);
    }
    entry_pointer::commit(navigation, host_serial);
    navigation
        .window_mut()
        .commit_auxiliary_paint(host_serial, host_at);
    frame.commit_other_entry_rows(navigation, host_serial, host_at);
}

// Publication must not inline its cold/error temporaries into the loop.
#[inline(never)]
pub(super) fn publish<Storage: AsRef<FrameScratch>>(
    facets: PresentFacets<'_>,
    output: &mut impl FrameOutput,
    draft: Draft<Ready, Storage>,
    startup: Option<StartupAdmission<'_, '_>>,
) -> io::Result<PresentedOutcome> {
    let PresentFacets {
        navigation,
        frame,
        messages,
    } = facets;
    let FrameData {
        layout,
        frame_started,
        writing,
    } = *draft;
    let Draft {
        storage: _,
        cause: _cause,
        stage: _,
    } = draft;
    // Carry same-row accepted proofs once every layer is drawn. Shifted body
    // proofs were staged with their new witness when the body was planned.
    frame
        .display
        .presenter
        .keep_presented_body(&mut frame.display.canvas);
    if output.region_changed() {
        frame.display.presenter.invalidate();
    }
    frame
        .display
        .presenter
        .set_region(output.origin(), output.inline());
    let kept_body_rows = frame.display.canvas.keeps_body()
        && frame.display.presenter.presented_serial().is_some()
        && frame.display.presenter.keeps_image(&frame.display.canvas);
    let composite_done = Instant::now();
    frame
        .input
        .interaction_timing
        .milestone(crate::event_trace::Milestone::CompositeDone, composite_done);
    frame
        .input
        .interaction_timing
        .phase(crate::event_trace::Phase::Encode, composite_done);
    let hand_pointer = frame.input.overlay.is_none()
        && navigation
            .source_view
            .as_ref()
            .map_or_else(|| navigation.app.hovering_link(), SourceView::hovering_link);
    frame.display.presenter.set_pointer_shape(hand_pointer);
    let mut flushed_at = None;
    let mut changed_at_flush = false;
    let timing = &mut frame.input.interaction_timing;
    let presented =
        frame
            .display
            .presenter
            .present_observed(output, &mut frame.display.canvas, |event| {
                let now = Instant::now();
                match event {
                    super::presenter::PresentationEvent::Encoded => {
                        timing.milestone(crate::event_trace::Milestone::ScreenUpdateReady, now);
                        timing.phase(crate::event_trace::Phase::Write, now);
                    }
                    super::presenter::PresentationEvent::Flushed { changed } => {
                        timing.flushed(now, changed);
                        changed_at_flush = changed;
                        flushed_at = Some(now);
                    }
                }
            });
    if presented.is_err() {
        key_input::invalidate_terminal_region();
        frame.display.accepted_parked.clear();
        commit_preview_paints(navigation, frame, None, None);
    }
    presented?;
    let written = frame.display.presenter.last_written();
    frame.input.interaction_timing.presentation(
        flushed_at.expect("successful presentation flushes output"),
        changed_at_flush,
        frame.selection.id(),
        frame
            .display
            .presenter
            .presented_serial()
            .expect("successful presentation has an identity"),
        written,
        kept_body_rows,
    );
    frame.commit_parked_link_witnesses(navigation);
    key_input::accept_terminal_region(output.origin(), frame.display.canvas.height());
    output.mark_presented(frame.display.canvas.cursor());
    let serial = frame.display.presenter.presented_serial();
    commit_preview_paints(navigation, frame, serial, flushed_at);
    frame.display.presented = layout;
    if frame.input.deferred_event.is_none()
        && matches!(
            frame.input.replay_after_present.as_ref(),
            Some(frame_state::ReplayAfterPresent::Press(_))
        )
    {
        if let Some(frame_state::ReplayAfterPresent::Press(event)) =
            frame.input.replay_after_present.take()
        {
            frame.input.deferred_event =
                Some(super::interaction_input::InputEvent::synthetic(event));
        }
    }
    let wait = frame.display.timer.wait;
    if let Some(outlier) = frame.display.timer.presented(writing, Instant::now()) {
        // Over budget: to `*log*` only, never the echo area.
        messages.push_frame(frame_report(
            outlier,
            navigation,
            frame.display.surface,
            frame.display.presenter.last_written(),
            wait,
        ));
    }
    // Pacing bounds terminal output. A flush that changed nothing on the
    // terminal (no clear, cursor or row) sent only the synchronized-update
    // brackets, so it does not start an interval for the next real frame.
    if changed_at_flush {
        frame.display.last_frame = Some(frame_started);
    }
    let startup_buffers = startup.and_then(|startup| startup.extras.after_present(startup.path));
    super::preparation::prepare_tree_width(navigation, !frame.input.overlay.is_none());
    frame.display.redraw = false;
    let link = frame.take_presented_link(navigation, layout);
    Ok(PresentedOutcome {
        link,
        flushed_at: flushed_at.expect("successful presentation reports its flush"),
        startup_buffers,
    })
}

#[cfg(test)]
mod publication_tests {
    use super::*;

    #[test]
    fn cursor_publication_has_no_payload_or_allocation() {
        assert_eq!(std::mem::size_of::<CursorPublication>(), 0);
        assert_eq!(std::mem::size_of::<CursorPublicationState>(), 1);
        assert_eq!(
            std::mem::size_of::<Draft<Composing>>(),
            std::mem::size_of::<Draft<Ready>>()
        );
        let mut state = CursorPublicationState::default();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            state.fresh_input(CursorPublication::controller());
            state.activate();
            let CursorPublicationState::Admitted(_permit) = std::mem::take(&mut state) else {
                panic!("fresh admission owns a permit");
            };
            state = CursorPublicationState::Published;
            state.independent();
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn borrowed_draft_transports_only_storage_and_publication_authority() {
        assert!(
            std::mem::size_of::<Draft<Ready, &mut FrameScratch>>()
                <= 2 * std::mem::size_of::<usize>()
        );
    }

    #[test]
    fn synthetic_resolution_cannot_issue_cursor_authority() {
        let mut state = CursorPublicationState::default();
        state.activate();
        assert!(matches!(state, CursorPublicationState::None));
        state = CursorPublicationState::Published;
        state.activate();
        assert!(matches!(state, CursorPublicationState::Published));
        state.independent();
        state.activate();
        assert!(matches!(state, CursorPublicationState::None));
    }

    #[test]
    fn independent_work_preserves_an_unpublished_cursor_admission() {
        let mut state = CursorPublicationState::default();
        state.fresh_input(CursorPublication::controller());
        state.activate();
        state.independent();
        assert!(matches!(state, CursorPublicationState::Admitted(_)));
        state = CursorPublicationState::Published;
        state.independent();
        assert!(matches!(state, CursorPublicationState::None));
    }
}
