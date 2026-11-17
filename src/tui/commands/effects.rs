//! The one applier of the command effect contract
//! ([`pere_core::command_effect`]). A native command body runs here on the
//! selected window's borrowed source and its answer is applied at once; a
//! guest command's answer arrives later from a worker and goes through the
//! same view application and message publication.

use super::super::text_prompt;
use super::*;
use pere_core::command_effect::{CommandInput, Effect, Effects, NativeAnswer, NativeCommand};

/// Run `native`'s body on the selected window's source and apply its
/// answer. The session's answer buffer is reused, so a body that only moves
/// point allocates nothing once warm. The viewer reads no numeric prefix
/// yet, so the input's prefix is 1, as a guest command's is.
pub(in crate::tui) fn run_native(
    runtime: &mut SessionRuntime,
    command: keymap::Command,
    native: &'static NativeCommand,
) -> Executed {
    run_native_with(runtime, command, native, None)
}

/// [`run_native`] with `argument`, the text a prompt read, at its byte.
fn run_native_with(
    runtime: &mut SessionRuntime,
    command: keymap::Command,
    native: &'static NativeCommand,
    argument: Option<(&str, usize)>,
) -> Executed {
    let mut answer = std::mem::take(&mut runtime.command_effects);
    answer.clear();
    let ran = match runtime.navigation.selected_view().command_source() {
        Some((text, byte, after)) => {
            let (byte, after) = argument.map_or((byte, after), |(_, at)| (at, false));
            (native.body)(
                &CommandInput {
                    text,
                    byte,
                    after,
                    prefix: 1,
                    argument: argument.map(|(text, _)| text),
                },
                &mut answer,
            );
            true
        }
        None => false,
    };
    if ran {
        apply(runtime, command, &mut answer);
    } else {
        runtime
            .navigation
            .echo("This buffer has no command source".to_owned());
    }
    runtime.command_effects = answer;
    Ok(Some(Redraw))
}

/// The minibuffer's text for a native command's prompt was accepted: run
/// the command again at the prompt's byte with the text, while the window
/// still shows what the command saw.
pub(in crate::tui) fn prompt_accepted(
    runtime: &mut SessionRuntime,
    purpose: text_prompt::Purpose,
    text: &str,
) {
    let text_prompt::Purpose::Argument { command, byte } = purpose else {
        return;
    };
    if !survey::take_prompt_origin(&mut runtime.navigation) {
        return;
    }
    if let keymap::Command::Registered(descriptor) = command
        && let keymap::registry::CommandBody::Effects(native) = descriptor.body
    {
        let _ = run_native_with(runtime, command, native, Some((text, byte)));
    }
}

/// Apply a native body's whole answer to the selected window, or refuse it
/// whole: every point must be one the window accepts, a file edit must
/// replace parts of the window's text, and a native input lends no outline
/// nodes for folds to name, so `SetFolds` is refused. Its point and
/// messages land first; then the survey writer, the one guarded file-edit
/// owner, saves its file edit, and its prompt opens.
fn apply(runtime: &mut SessionRuntime, command: keymap::Command, answer: &mut NativeAnswer) {
    let edit = answer.take_edit();
    let prompt = answer.take_prompt();
    let effects = &answer.effects;
    let view = runtime.navigation.selected_view();
    let invalid = edit.as_ref().is_some_and(|edit| {
        view.command_source()
            .is_none_or(|(text, _, _)| !edit.valid(text))
    }) || effects.effects.iter().any(|effect| match *effect {
        Effect::MovePoint { byte, .. } => !view.command_accepts_byte(byte as usize),
        Effect::SetFolds { .. } => true,
        Effect::Message { .. } => false,
    });
    if invalid {
        refuse(runtime);
        return;
    }
    apply_to_view(runtime.navigation.selected_view_mut(), effects);
    publish_messages(runtime, effects);
    if let Some(edit) = edit {
        survey::save(&mut runtime.navigation, command.identity().mode, edit);
    }
    if let Some(prompt) = prompt {
        survey::open_prompt(
            &mut runtime.navigation,
            &mut runtime.frame.input.overlay,
            command,
            prompt,
        );
    }
}

fn refuse(runtime: &mut SessionRuntime) {
    let error = "Command returned an invalid effect".to_owned();
    runtime.messages.push_error(error.clone());
    runtime.messages.mark_echo_logged(&error);
    runtime.navigation.echo(error);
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
