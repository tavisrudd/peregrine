//! The one applier of the command effect contract
//! ([`pere_core::command_effect`]). A native command body runs here on the
//! selected window's borrowed source and its answer is applied at once; a
//! guest command's answer arrives later from a worker and goes through the
//! same view application and message publication.

use super::*;
use pere_core::command_effect::{CommandInput, Effect, Effects, NativeAnswer, NativeCommand};

/// Run `native`'s body on the selected window's source and apply its
/// answer. The session's answer buffer is reused, so a body that only moves
/// point allocates nothing once warm. The viewer reads no numeric prefix
/// yet, so the input's prefix is 1, as a guest command's is.
pub(in crate::tui) fn run_native(
    runtime: &mut SessionRuntime,
    native: &'static NativeCommand,
) -> Executed {
    let mut answer = std::mem::take(&mut runtime.command_effects);
    answer.clear();
    let ran = match runtime.navigation.selected_view().command_source() {
        Some((text, byte, after)) => {
            (native.body)(
                &CommandInput {
                    text,
                    byte,
                    after,
                    prefix: 1,
                    argument: None,
                },
                &mut answer,
            );
            true
        }
        None => false,
    };
    if ran {
        apply(runtime, &mut answer);
    } else {
        runtime
            .navigation
            .echo("This buffer has no command source".to_owned());
    }
    runtime.command_effects = answer;
    Ok(Some(Redraw))
}

/// Apply a native body's whole answer to the selected window, or refuse it
/// whole: every point must be one the window accepts, and a native input
/// lends no outline nodes for folds to name, so `SetFolds` is refused.
/// A file edit or a prompt has no applier yet and is refused too.
fn apply(runtime: &mut SessionRuntime, answer: &mut NativeAnswer) {
    let unapplied = answer.take_edit().is_some() | answer.take_prompt().is_some();
    let effects = &answer.effects;
    let view = runtime.navigation.selected_view();
    let invalid = unapplied
        || effects.effects.iter().any(|effect| match *effect {
            Effect::MovePoint { byte, .. } => !view.command_accepts_byte(byte as usize),
            Effect::SetFolds { .. } => true,
            Effect::Message { .. } => false,
        });
    if invalid {
        let error = "Command returned an invalid effect".to_owned();
        runtime.messages.push_error(error.clone());
        runtime.messages.mark_echo_logged(&error);
        runtime.navigation.echo(error);
        return;
    }
    apply_to_view(runtime.navigation.selected_view_mut(), effects);
    publish_messages(runtime, effects);
}

/// Apply point, mark and fold effects to `view`, then push the marks the
/// answer asked for.
pub(in crate::tui) fn apply_to_view(view: &mut dyn buffer::SelectedView, effects: &Effects) {
    for mark in view.command_apply(effects) {
        view.command_push_mark(mark);
    }
}

/// Echo and log the answer's messages, after its other effects have landed.
pub(in crate::tui) fn publish_messages(runtime: &mut SessionRuntime, effects: &Effects) {
    for effect in &effects.effects {
        if let Effect::Message {
            first,
            count,
            level,
        } = *effect
        {
            let text = effects.message_text(first, count).to_owned();
            match level {
                1 => runtime.messages.push_warning(text.clone()),
                2 => runtime.messages.push_error(text.clone()),
                _ => runtime.messages.push(text.clone()),
            }
            runtime.messages.mark_echo_logged(&text);
            runtime.navigation.echo(text);
        }
    }
    runtime.frame.display.redraw.request();
}

#[cfg(test)]
mod tests;
