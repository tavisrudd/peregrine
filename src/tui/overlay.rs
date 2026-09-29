//! The frame's overlay: the one minibuffer menu (find file, marked buffers,
//! mark ring, `M-x`, definitions) or full-frame panel (file info) over the
//! window, and the commands that open one.

use super::{
    canvas::Canvas,
    command_palette::CommandPalette,
    file_info::FileInfo,
    file_location,
    file_picker::FilePicker,
    keymap::{Command as ViewCommand, Mode as KeyMode},
    mark_picker::MarkPicker,
    message_log,
    navigation::Navigation,
    source_view::SourceView,
    xref::XrefPicker,
    App, GlobalMarkRing, ScreenSize,
};
use std::{
    io,
    path::{Path, PathBuf},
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
    /// Find file (`x f`), marked buffers (`x b`) or the message log. Boxed
    /// like the mark picker: it holds the window it opened from.
    FilePicker(Box<FilePicker>),
    /// The global mark ring (`r`). Boxed: the picker holds the whole window
    /// it opened from, and moves by value through its input handler.
    MarkPicker(Box<MarkPicker>),
    /// `M-x`.
    CommandPalette(CommandPalette),
    /// Definition candidates (`M-.`).
    Xref(XrefPicker),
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
            Self::FilePicker(_) | Self::MarkPicker(_) | Self::CommandPalette(_) | Self::Xref(_)
        )
    }

    /// The minor mode whose key map the overlay's minibuffer uses.
    pub(super) fn key_mode(&self) -> Option<KeyMode> {
        match self {
            Self::CommandPalette(_) => Some(KeyMode::CommandPalette),
            Self::Xref(_) => Some(KeyMode::Xref),
            Self::FilePicker(picker) => Some(if picker.is_project_files() {
                KeyMode::FindFile
            } else {
                KeyMode::BufferSearch
            }),
            Self::MarkPicker(_) => Some(KeyMode::MarkSearch),
            Self::None | Self::FileInfo(_) => None,
        }
    }

    /// Draws a menu over the window already in `frame`. The file information
    /// panel is presented on its own and draws nothing here.
    pub(super) fn draw(
        &mut self,
        frame: &mut Canvas,
        app: &App,
        source_view: Option<&SourceView>,
        screen: ScreenSize,
    ) -> io::Result<()> {
        match self {
            Self::FilePicker(picker) => picker.draw(frame, app, source_view),
            Self::MarkPicker(picker) => picker.draw(frame, app, source_view),
            Self::CommandPalette(palette) => palette.draw(frame, app, source_view),
            Self::Xref(picker) => picker.draw(frame, screen.width, screen.height),
            Self::None | Self::FileInfo(_) => Ok(()),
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

    pub(super) fn take_xref(&mut self) -> Option<XrefPicker> {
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
    app: &mut App,
    source_view: &mut Option<SourceView>,
    current_path: &Path,
    current_revision: Option<&str>,
    recent_files: &[PathBuf],
) -> FilePicker {
    let current = file_location(app, source_view.as_ref(), current_path, current_revision);
    let recent: Vec<_> = recent_files.iter().rev().cloned().collect();
    let picker = FilePicker::new(&current.path, &recent);
    picker.adjust_viewport(app, source_view);
    picker
}

fn marked_buffer_picker(
    app: &mut App,
    source_view: &mut Option<SourceView>,
    current_path: &Path,
    current_revision: Option<&str>,
    global_marks: &GlobalMarkRing,
) -> FilePicker {
    let current = file_location(app, source_view.as_ref(), current_path, current_revision);
    let paths: Vec<_> = global_marks
        .earlier_files
        .iter()
        .rev()
        .map(|mark| mark.path.clone())
        .collect();
    let picker = FilePicker::marked_buffers(&current.path, &paths);
    picker.adjust_viewport(app, source_view);
    picker
}

/// The overlay a command opens: find file, marked buffers or file info. Key
/// bindings, the modeline click and `M-x` all open them through here.
pub(super) fn command_overlay(
    command: ViewCommand,
    nav: &mut Navigation,
    root_path: &Path,
    recent_files: &[PathBuf],
) -> Option<Overlay> {
    match command {
        ViewCommand::OpenProjectFile => Some(Overlay::FilePicker(Box::new(project_file_picker(
            &mut nav.app,
            &mut nav.source_view,
            if nav.current_path == Path::new(message_log::LOG_PATH) {
                root_path
            } else {
                &nav.current_path
            },
            nav.current_revision.as_deref(),
            recent_files,
        )))),
        ViewCommand::OpenMarkedBuffer => Some(Overlay::FilePicker(Box::new(marked_buffer_picker(
            &mut nav.app,
            &mut nav.source_view,
            &nav.current_path,
            nav.current_revision.as_deref(),
            &nav.global_marks,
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
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{CommandPalette, Overlay};

    #[test]
    fn overlay_take_keeps_a_different_overlay_open() {
        let mut overlay = Overlay::CommandPalette(CommandPalette::new());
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
