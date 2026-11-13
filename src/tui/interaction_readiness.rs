//! Shared completion facts for interaction timing and frame observation.
use super::{frame_state::SessionRuntime, overlay::Overlay};

/// Timing retains the loop's ordinary peer refresh before its geometry check.
pub(super) fn phases(runtime: &mut SessionRuntime, external_pending: bool) -> (bool, bool) {
    let (task_ready, render_ready) = base_phases::<false>(runtime, external_pending);
    let render_ready = render_ready && !runtime.other_window_geometry_pending();
    (task_ready, render_ready)
}

fn base_phases<const FRAME: bool>(
    runtime: &SessionRuntime,
    external_pending: bool,
) -> (bool, bool) {
    let task_ready = !external_pending
        && !(if FRAME {
            task_pending_for::<true>(runtime)
        } else {
            task_pending(runtime)
        });
    (task_ready, task_ready && !render_pending(runtime))
}

/// Frame-wide completion adds queued input and visible peer readiness to the
/// same foreground predicates used by interaction timing.
pub(super) fn frame_complete(runtime: &SessionRuntime, external_pending: bool) -> bool {
    if !base_phases::<true>(runtime, external_pending).1 {
        return false;
    }
    runtime.accepted_windows_ready()
}

/// The pending interaction may close only after its foreground result exists.
/// Detached discovery, syntax prefetch, fades and idle metadata are not barriers.
pub(super) fn pending(runtime: &SessionRuntime) -> bool {
    pending_for::<false>(runtime)
}

fn pending_for<const FRAME: bool>(runtime: &SessionRuntime) -> bool {
    task_pending_for::<FRAME>(runtime) || render_pending(runtime)
}

fn render_pending(runtime: &SessionRuntime) -> bool {
    runtime.navigation.staging()
        || runtime.navigation.window().interaction_pending()
        || overlay_pending(&runtime.frame.input.overlay)
}

/// Command/query execution is complete before render-only layout and styling.
/// Preview loading is independent follow-up work; explicit acceptance still
/// waits for its selected provider through the existing preview adapter.
/// The intentional which-key delay is not task work: map activation settles
/// with its own frame; the deadline starts an independent help-setup event.
pub(super) fn task_pending(runtime: &SessionRuntime) -> bool {
    task_pending_for::<false>(runtime)
}

fn task_pending_for<const FRAME: bool>(runtime: &SessionRuntime) -> bool {
    #[cfg(feature = "ext")]
    if runtime
        .extensions
        .as_ref()
        .is_some_and(super::commands::guest::GuestCommands::pending)
    {
        return true;
    }
    let navigation = &runtime.navigation;
    let input = &runtime.frame.input;
    navigation.stage_wait.is_some()
        || if FRAME {
            runtime.editor.pending()
        } else {
            runtime
                .editor
                .holds_event(input.interaction_timing.current_context())
        }
        || navigation.pending_initial_source.is_some()
        || navigation.pending_source_open.is_some()
        || runtime.frame.display.initial_resource.pending()
        || input.window_wait.is_some()
        || input.pending_cursor.is_some()
        || input.pending_search_command.is_some()
        || (FRAME
            && (!input.typeahead.is_empty()
                || !input.pending_search_commands.is_empty()
                || input.executing_search_command.is_some()
                || input.snapshot_refresh_pending))
        || input.has_deferred_input()
        || input.replay_after_present.is_some()
        || input
            .xref_pending
            .as_ref()
            .is_some_and(|picker| picker.waiting())
        || navigation.window().interaction_task_pending()
        || overlay_task_pending(&input.overlay)
}

fn overlay_task_pending(overlay: &Overlay) -> bool {
    match overlay {
        Overlay::Zoxide(menu) => menu.interaction_task_pending(),
        // These owners share the host-only readiness adapter.
        other => overlay_pending(other),
    }
}

fn overlay_pending(overlay: &Overlay) -> bool {
    match overlay {
        Overlay::FilePicker(picker) => picker.interaction_pending(),
        Overlay::Zoxide(menu) => menu.interaction_pending(),
        Overlay::MarkPicker(picker) => {
            picker.label_job.is_some() || picker.preview.interaction_waiting()
        }
        Overlay::Xref(picker) => picker.waiting() || picker.preview.interaction_waiting(),
        Overlay::None
        | Overlay::FileInfo(_)
        | Overlay::CommandPalette(_)
        | Overlay::Choice(_)
        | Overlay::Confirm(_)
        | Overlay::TextPrompt(_) => false,
    }
}

#[cfg(test)]
mod tests;
