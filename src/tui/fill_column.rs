//! The buffer-local fill column commands.
use super::{
    keymap::Command,
    navigation::Navigation,
    overlay::Overlay,
    text_prompt::{Purpose, TextPrompt},
};
use crate::document::OrgCapabilities as _;

/// `core/set-fill-column` and `core/fill-column-reset`: set the fill column
/// of the buffer on screen, which every window of it follows and no other
/// buffer does. Setting asks for the column in the minibuffer.
pub(super) fn dispatch(nav: &mut Navigation, overlay: &mut Overlay, command: Command) {
    if nav.source_view.is_some() || nav.app.buffer.major_mode().document().is_none() {
        nav.echo("This buffer is not filled".to_owned());
        return;
    }
    match command {
        Command::SetFillColumn => {
            let current = nav.app.paragraph_layout.fill_column();
            TextPrompt::open(&mut nav.app, &mut nav.source_view);
            *overlay = Overlay::TextPrompt(TextPrompt::new(
                "Set fill column to:",
                current.to_string(),
                Purpose::FillColumn,
            ));
        }
        Command::FillColumnReset => apply(nav, None),
        _ => {}
    }
}

/// The minibuffer's text for `Purpose::FillColumn` was accepted.
pub(super) fn prompt_accepted(nav: &mut Navigation, text: &str) {
    match text.trim().parse::<usize>() {
        Ok(column) => apply(nav, Some(column)),
        Err(_) => nav.echo(format!("Not a column number: {}", text.trim())),
    }
}

/// Give the buffer `column` (kept within the allowed range) or, with
/// `None`, the column the file sets for itself or else the default; the
/// window reflows now and point stays on its
/// source position.
fn apply(nav: &mut Navigation, column: Option<usize>) {
    let range = crate::render::FILL_COLUMN_RANGE;
    let next = column.map(|column| column.clamp(*range.start(), *range.end()));
    nav.app.buffer.shared_state().set_fill_column(next);
    nav.app.refresh_buffer_state();
    let shown = nav.app.paragraph_layout.fill_column();
    let width = super::window::render_width(nav.app.rendered_width);
    let mut message = format!("Fill column {shown}");
    match column {
        None if nav
            .app
            .buffer
            .prepared_document()
            .file_fill_column()
            .is_some() =>
        {
            message.push_str(" (the file's)")
        }
        None => message.push_str(" (the default)"),
        Some(asked) if Some(asked) != next => {
            message.push_str(&format!(
                " (kept within {}..{})",
                range.start(),
                range.end()
            ));
        }
        Some(_) => {}
    }
    if shown > width {
        message.push_str(&format!(", rows wrap at {width}"));
    }
    nav.echo(message);
}

#[cfg(test)]
mod tests;
