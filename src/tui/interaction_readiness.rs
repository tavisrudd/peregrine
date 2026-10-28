//! Read-only completion barriers for observed interaction latency.
//! These questions do not schedule work, hold presentation or dispatch commands.
use super::{frame_state::SessionRuntime, overlay::Overlay};

/// The pending interaction may close only after its foreground result exists.
/// Detached discovery, syntax prefetch, fades and idle metadata are not barriers.
pub(super) fn pending(runtime: &SessionRuntime) -> bool {
    task_pending(runtime)
        || runtime.navigation.staging()
        || runtime.navigation.window().interaction_pending()
        || overlay_pending(&runtime.frame.input.overlay)
}

/// Command/query execution is complete before render-only layout and styling.
/// Preview loading is independent follow-up work; explicit acceptance still
/// waits for its selected provider through the existing preview adapter.
/// The intentional which-key delay is not task work: map activation settles
/// with its own frame; the deadline starts an independent help-setup event.
pub(super) fn task_pending(runtime: &SessionRuntime) -> bool {
    let navigation = &runtime.navigation;
    let input = &runtime.frame.input;
    navigation.stage_wait.is_some()
        || runtime
            .editor
            .holds_event(input.interaction_timing.current_context())
        || navigation.pending_initial_source.is_some()
        || navigation.pending_source_open.is_some()
        || runtime.frame.display.initial_resource.pending()
        || input.window_wait.is_some()
        || input.pending_cursor.is_some()
        || input.pending_search_command.is_some()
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
