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
    pub initial_source_ready: bool,
    pub path: &'a Path,
}

pub(super) struct PresentedOutcome {
    pub link: Option<buffer::SelectedLink>,
    pub flushed_at: Instant,
    pub startup_buffers: Option<navigation::StartupBuffers>,
}

pub(super) fn present(
    facets: PresentFacets<'_>,
    output: &mut impl FrameOutput,
    ghosting: bool,
    menu_active: bool,
    startup: Option<StartupAdmission<'_, '_>>,
) -> io::Result<PresentedOutcome> {
    // Anchor cadence before canvas work and transport, so their elapsed time
    // belongs to this interval rather than delaying the next one again.
    let frame_started = Instant::now();
    let PresentFacets {
        navigation,
        frame,
        messages,
    } = facets;
    frame
        .input
        .interaction_timing
        .phase(crate::event_trace::Phase::Composite, frame_started);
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
    frame
        .display
        .canvas
        .begin_frame(screen_width, screen_height);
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
    if let Overlay::FileInfo(info) = &mut frame.input.overlay {
        // The page covers every window.
        frame.display.others.clear();
        frame
            .display
            .canvas
            .copy_from(info.cached_canvas(screen_width, screen_height)?);
    } else if let Overlay::Zoxide(menu) = &mut frame.input.overlay {
        frame.display.others.clear();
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
        frame.draw_other_windows(navigation, layout)?;
        frame
            .input
            .overlay
            .draw(&mut frame.display.canvas, frame.display.surface, layout)?;
    }
    frame.display.prefix_menu.paint(&mut frame.display.canvas);
    let overlay_echo = match &frame.input.overlay {
        Overlay::FilePicker(picker) => frame_echo::OverlayEcho::Exclusive(picker.echo()),
        Overlay::Zoxide(menu) => frame_echo::OverlayEcho::Exclusive(menu.error()),
        Overlay::Xref(picker) => {
            frame_echo::OverlayEcho::Exclusive(picker.echo().or(picker.preview.error.as_deref()))
        }
        Overlay::MarkPicker(picker) => {
            frame_echo::OverlayEcho::Exclusive(picker.preview.error.as_deref())
        }
        Overlay::CommandPalette(_)
        | Overlay::ThemePicker(_)
        | Overlay::Confirm(_)
        | Overlay::TextPrompt(_) => frame_echo::OverlayEcho::Exclusive(None),
        Overlay::None | Overlay::FileInfo(_) => frame_echo::OverlayEcho::Ordinary,
    };
    let prompt = match &frame.input.overlay {
        Overlay::Zoxide(menu) => menu.minibuffer_prompt(),
        Overlay::None => navigation.window().minibuffer_prompt(),
        _ => None,
    };
    let sources = frame_echo::EchoSources {
        overlay: overlay_echo,
        other_hover: frame_state::other_hover_echo(navigation, frame),
        source: navigation
            .source_view
            .as_ref()
            .and_then(SourceView::echo_message),
        document: navigation.app.echo_message.as_deref(),
        point_information: frame
            .point_information
            .echo(super::point_information::target(navigation)),
        overlay_menu_active: menu_active,
    };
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
    if output.region_changed() {
        frame.display.presenter.invalidate();
    }
    frame
        .display
        .presenter
        .set_region(output.origin(), output.inline());
    let composite_done = Instant::now();
    frame
        .input
        .interaction_timing
        .milestone(crate::event_trace::Milestone::CompositeDone, composite_done);
    frame
        .input
        .interaction_timing
        .phase(crate::event_trace::Phase::Encode, composite_done);
    let mut flushed_at = None;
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
                        timing.milestone(crate::event_trace::Milestone::Flushed, now);
                        timing.feedback(now, changed);
                        flushed_at = Some(now);
                    }
                }
            });
    if presented.is_err() {
        key_input::invalidate_terminal_region();
        frame.display.accepted_parked.clear();
    }
    presented?;
    frame.commit_parked_link_witnesses(navigation);
    key_input::accept_terminal_region(output.origin(), frame.display.canvas.height());
    output.mark_presented(frame.display.canvas.cursor());
    let serial = frame.display.presenter.presented_serial();
    if let Some(preview) = frame.input.overlay.preview_mut() {
        preview.commit_paint(serial);
    }
    if frame.input.overlay.is_none() {
        if let Some(entries) = &mut navigation.app.entries {
            entries.commit_preview_paint(serial);
        }
    }

    if let Overlay::Zoxide(menu) = &mut frame.input.overlay {
        entry_pointer::commit_window(menu.entries_mut(), serial);
        menu.entries_mut().commit_preview_paint(serial);
    }
    entry_pointer::commit(navigation, frame.display.presenter.presented_serial());
    navigation.window_mut().commit_auxiliary_paint(serial);
    frame.commit_other_entry_rows(navigation);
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
    if let Some(outlier) = frame.display.timer.presented(writing, Instant::now()) {
        // Over budget: to `*log*` only, never the echo area.
        messages.push_frame(frame_report(
            outlier,
            navigation,
            &frame.input.keymap,
            frame.display.surface,
            frame.display.presenter.last_written(),
        ));
    }
    let hand_pointer = frame.input.overlay.is_none()
        && navigation
            .source_view
            .as_ref()
            .map_or_else(|| navigation.app.hovering_link(), SourceView::hovering_link);
    frame
        .display
        .presenter
        .set_pointer_shape(output, hand_pointer)?;
    frame.display.last_frame = Some(frame_started);
    let startup_buffers = startup.and_then(|startup| {
        startup
            .extras
            .after_present(startup.initial_source_ready, startup.path)
    });
    frame.display.redraw = false;
    let link = frame.take_presented_link(navigation, layout);
    Ok(PresentedOutcome {
        link,
        flushed_at: flushed_at.expect("successful presentation reports its flush"),
        startup_buffers,
    })
}
