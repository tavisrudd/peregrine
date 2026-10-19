//! The frame's overlay: the one minibuffer menu (find file, marked buffers,
//! mark ring, `M-x`, definitions, choice lists), full-frame panel (file info) or
//! confirmation window over the window, and the commands that open one.

use super::{
    canvas::Canvas,
    choice_list::ChoiceList,
    command_palette::CommandPalette,
    confirm::Confirmation,
    faces,
    file_info::FileInfo,
    file_location,
    file_picker::FilePicker,
    frame_rate::{self, FrameRate},
    keymap::{Command as ViewCommand, Mode as KeyMode},
    mark_picker::MarkPicker,
    navigation::Navigation,
    preview::Preview,
    text_prompt::TextPrompt,
    theme_picker::{self, Purpose as ThemePurpose},
    window::{FrameLayout, WindowRef},
    xref::XrefPicker,
    ScreenSize,
};
use std::{
    io,
    path::{Path, PathBuf},
    time::Instant,
};

/// What covers the frame besides its window: at most one minibuffer menu or
/// panel. It is frame-local state (one frame today). Being one value, two
/// menus can never be open at once, and drawing and key dispatch match on it
/// instead of trusting a precedence order.
#[derive(Default)]
pub(super) enum Overlay {
    #[default]
    None,
    /// The file information panel (`x i`), which replaces the whole frame.
    FileInfo(FileInfo),
    /// Find file (`x f`) or marked buffers (`x b`). Boxed
    /// like the mark picker: it holds the window it opened from.
    FilePicker(Box<FilePicker>),
    /// Zoxide directory choices using the shared entry controller.
    Zoxide(Box<super::zoxide::Menu>),
    /// The global mark ring (`r`). Boxed: the picker holds the whole window
    /// it opened from, and moves by value through its input handler.
    MarkPicker(Box<MarkPicker>),
    /// `M-x`.
    CommandPalette(CommandPalette),
    /// Definition or reference candidates (`M-.`, `M-k`), previewed in
    /// the window. Boxed like the mark picker: it holds its preview.
    Xref(Box<XrefPicker>),
    /// A shared choice list (`core/choice-list-mode`): `M-x load-theme`,
    /// `enable-theme`, `disable-theme` and `set-frame-rate`.
    Choice(ChoiceList),
    /// A yes-or-no question in the confirmation window
    /// (`core/confirm-mode`), such as whether to open a web link.
    Confirm(Confirmation),
    /// A line of text read in the minibuffer, such as a survey's other
    /// answer.
    TextPrompt(TextPrompt),
}

impl Overlay {
    pub(super) fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }

    /// A minibuffer menu drawn below the window, as opposed to no overlay or
    /// the full-frame file information panel.
    pub(super) fn is_menu(&self) -> bool {
        matches!(
            self,
            Self::FilePicker(_)
                | Self::Zoxide(_)
                | Self::MarkPicker(_)
                | Self::CommandPalette(_)
                | Self::Xref(_)
                | Self::Choice(_)
                | Self::TextPrompt(_)
        )
    }

    /// The minor mode whose key map the overlay's minibuffer uses.
    pub(super) fn key_mode(&self) -> Option<KeyMode> {
        match self {
            Self::CommandPalette(_) => Some(KeyMode::CommandPalette),
            Self::Xref(_) => Some(KeyMode::Xref),
            Self::Zoxide(_) => Some(KeyMode::Zoxide),
            Self::Choice(_) => Some(KeyMode::ChoiceList),
            Self::FilePicker(picker) => Some(if picker.is_project_files() {
                KeyMode::FindFile
            } else {
                KeyMode::BufferSearch
            }),
            Self::MarkPicker(_) => Some(KeyMode::MarkSearch),
            Self::Confirm(_) => Some(KeyMode::Confirm),
            Self::TextPrompt(_) => Some(KeyMode::Minibuffer),
            Self::None | Self::FileInfo(_) => None,
        }
    }

    /// Draws a menu over the window already in `frame`, in the frame's own
    /// resolved panel rectangles, whatever the window shows. The
    /// file information panel is presented on its own and draws nothing here.
    pub(super) fn draw(
        &mut self,
        frame: &mut Canvas,
        screen: ScreenSize,
        layout: FrameLayout,
    ) -> io::Result<()> {
        match self {
            Self::FilePicker(picker) => picker.draw(frame, screen, layout),
            Self::Zoxide(menu) => menu.draw(frame, layout),
            Self::MarkPicker(picker) => picker.draw(frame, screen, layout),
            Self::CommandPalette(palette) => palette.draw(frame, screen, layout),
            Self::Xref(picker) => picker.draw(frame, layout),
            Self::Choice(list) => {
                list.draw(frame, screen, layout);
                Ok(())
            }
            Self::Confirm(confirmation) => {
                confirmation.draw(frame, screen);
                Ok(())
            }
            Self::TextPrompt(prompt) => {
                prompt.draw(frame, layout);
                Ok(())
            }
            Self::None | Self::FileInfo(_) => Ok(()),
        }
    }

    /// When the event loop must wake for the overlay even with no input:
    /// the confirmation window's next countdown step.
    pub(super) fn due(&self) -> Option<Instant> {
        match self {
            Self::Confirm(confirmation) => Some(confirmation.due()),
            _ => None,
        }
    }

    pub(super) fn take_text_prompt(&mut self) -> Option<TextPrompt> {
        match std::mem::take(self) {
            Self::TextPrompt(prompt) => Some(prompt),
            other => {
                *self = other;
                None
            }
        }
    }

    pub(super) fn take_confirmation(&mut self) -> Option<Confirmation> {
        match std::mem::take(self) {
            Self::Confirm(confirmation) => Some(confirmation),
            other => {
                *self = other;
                None
            }
        }
    }

    /// The preview of a picker that previews its selection in the window.
    pub(super) fn preview_mut(&mut self) -> Option<&mut Preview> {
        match self {
            Self::FilePicker(picker) => Some(&mut picker.preview),
            Self::MarkPicker(picker) => Some(&mut picker.preview),
            Self::Xref(picker) => Some(&mut picker.preview),
            _ => None,
        }
    }

    pub(super) fn take_file_picker(&mut self) -> Option<Box<FilePicker>> {
        match std::mem::take(self) {
            Self::FilePicker(picker) => Some(picker),
            other => {
                *self = other;
                None
            }
        }
    }

    pub(super) fn take_zoxide(&mut self) -> Option<Box<super::zoxide::Menu>> {
        match std::mem::take(self) {
            Self::Zoxide(menu) => Some(menu),
            other => {
                *self = other;
                None
            }
        }
    }

    pub(super) fn take_mark_picker(&mut self) -> Option<Box<MarkPicker>> {
        match std::mem::take(self) {
            Self::MarkPicker(picker) => Some(picker),
            other => {
                *self = other;
                None
            }
        }
    }

    pub(super) fn take_command_palette(&mut self) -> Option<CommandPalette> {
        match std::mem::take(self) {
            Self::CommandPalette(palette) => Some(palette),
            other => {
                *self = other;
                None
            }
        }
    }

    pub(super) fn take_choice_list(&mut self) -> Option<ChoiceList> {
        match std::mem::take(self) {
            Self::Choice(list) => Some(list),
            other => {
                *self = other;
                None
            }
        }
    }

    pub(super) fn take_xref(&mut self) -> Option<Box<XrefPicker>> {
        match std::mem::take(self) {
            Self::Xref(picker) => Some(picker),
            other => {
                *self = other;
                None
            }
        }
    }
}

fn project_file_picker(
    nav: &mut Navigation,
    listed_from: &Path,
    recent_files: &[PathBuf],
    height: usize,
) -> FilePicker {
    let current = file_location(
        &nav.app,
        nav.source_view.as_ref(),
        listed_from,
        nav.current_revision.as_deref(),
    );
    let recent: Vec<_> = recent_files.iter().rev().cloned().collect();
    let context = nav.filesystem_navigation_context();
    let mut picker =
        FilePicker::with_navigation(&current.path, &recent, nav.key(), context.as_deref());
    picker.adjust_viewport(nav, height);
    picker
}

fn marked_buffer_picker(
    nav: &mut Navigation,
    window_order: &[WindowRef],
    height: usize,
) -> FilePicker {
    let paths = nav.buffer_list(window_order.iter().copied()).paths();
    let context = nav.filesystem_navigation_context();
    let mut picker = FilePicker::marked_buffers_with_navigation(
        &nav.current_path,
        &paths,
        nav.key(),
        context.as_deref(),
    );
    picker.adjust_viewport(nav, height);
    picker
}

/// The overlay a command opens: find file, marked buffers, file info, the
/// theme picker or the frame-rate menu of a frame publishing at
/// `frame_rate`. Key bindings, the modeline click and `M-x` all open them
/// through here. A theme command with nothing to choose echoes why and
/// opens nothing (`Overlay::None`). `window_order` is the frame's live
/// windows in tree order, whose buffers the buffer list includes.
pub(super) fn command_overlay(
    command: ViewCommand,
    nav: &mut Navigation,
    root_path: &Path,
    recent_files: &[PathBuf],
    window_order: &[WindowRef],
    height: usize,
    frame_rate: FrameRate,
) -> Option<Overlay> {
    match command {
        ViewCommand::OpenProjectFile => {
            // A generated buffer has no directory of its own.
            let listed_from = if nav.major_mode().is_generated() {
                root_path.to_owned()
            } else {
                nav.current_path.clone()
            };
            Some(Overlay::FilePicker(Box::new(project_file_picker(
                nav,
                &listed_from,
                recent_files,
                height,
            ))))
        }
        ViewCommand::OpenMarkedBuffer => Some(Overlay::FilePicker(Box::new(marked_buffer_picker(
            nav,
            window_order,
            height,
        )))),
        ViewCommand::FileInfo => {
            let selected_id = if nav.source_view.is_none() {
                nav.app
                    .selected_outline_index()
                    .and_then(|index| nav.app.outline[index].id.clone())
            } else {
                None
            };
            Some(Overlay::FileInfo(FileInfo::open(
                nav.location().path,
                selected_id,
            )))
        }
        ViewCommand::LoadTheme | ViewCommand::EnableTheme | ViewCommand::DisableTheme => {
            let purpose = match command {
                ViewCommand::LoadTheme => ThemePurpose::Load,
                ViewCommand::EnableTheme => ThemePurpose::Enable,
                _ => ThemePurpose::Disable,
            };
            Some(
                match theme_picker::open(purpose, faces::faces_file(), faces::stack()) {
                    Ok(list) => {
                        list.adjust_viewport(&mut nav.app, &mut nav.source_view, height);
                        Overlay::Choice(list)
                    }
                    Err(message) => {
                        nav.echo(message);
                        Overlay::None
                    }
                },
            )
        }
        ViewCommand::SetFrameRate => {
            let list = frame_rate::menu(frame_rate);
            list.adjust_viewport(&mut nav.app, &mut nav.source_view, height);
            Some(Overlay::Choice(list))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{CommandPalette, Overlay};

    #[test]
    fn overlay_take_keeps_a_different_overlay_open() {
        let mut overlay = Overlay::CommandPalette(CommandPalette::new(
            &crate::tui::keymap::Keymap::document_defaults(),
            &crate::mode::ORG_MODE,
        ));
        assert!(overlay.is_menu());
        assert!(overlay.take_xref().is_none());
        assert!(overlay.take_file_picker().is_none());
        assert!(overlay.take_mark_picker().is_none());
        assert!(matches!(overlay, Overlay::CommandPalette(_)));
        assert!(overlay.take_command_palette().is_some());
        assert!(overlay.is_none());
        assert!(!overlay.is_menu());
    }
}
