//! The frame's overlay: the one minibuffer menu (find file, marked buffers,
//! mark ring, `M-x`, definitions, choice lists), full-frame panel (file info) or
//! confirmation window over the window, and the commands that open one.

use super::{
    ScreenSize,
    canvas::Canvas,
    choice_list::ChoiceList,
    command_palette::CommandPalette,
    confirm::Confirmation,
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
};
use crate::mode::ModeCapabilities as _;

use std::{
    io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// Work and input are independent capabilities of the active overlay.
pub(super) trait BackgroundWork {
    fn entry_host(&mut self) -> Option<&mut dyn EntryHost> {
        None
    }
    fn applicable(&self, navigation: &Navigation) -> bool;
    fn capture_origin(&mut self, navigation: &Navigation);
    fn pending_work(&self) -> bool;
    fn wait_interval(&self) -> Option<Duration>;
    fn fit(&mut self, screen: ScreenSize, interval: Duration);
    fn poll(&mut self) -> bool;
    fn take_completion(&mut self) -> Option<(Completion, Option<Box<FilePicker>>, bool)>;
}

pub(super) enum Completion {
    Cancel,
    /// Continue into the directory's listing.
    Accept {
        root: PathBuf,
        policy: super::root_policy::RootPolicy,
    },
    /// Take the directory as the menu's result: its listing opens and a
    /// standalone pick accepts its focused root.
    Finish {
        root: PathBuf,
        policy: super::root_policy::RootPolicy,
    },
}

pub(super) trait EntryHost {
    fn capabilities(&self) -> super::entry_view::EntryCapabilities;
    fn admission_applicable(&self, navigation: &Navigation) -> bool;
    fn entries_mut(&mut self) -> &mut super::entry_view::EntryWindow;
    fn command(
        &mut self,
        command: ViewCommand,
        key: Option<crossterm::event::KeyEvent>,
    ) -> super::entry_view::Action;
    fn paste(&mut self, text: &str);
    fn revoke_validation(&mut self);
}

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

// Each extraction restores a different active overlay unchanged.
macro_rules! take_overlay {
    ($name:ident, $variant:ident, $payload:ty) => {
        pub(super) fn $name(&mut self) -> Option<$payload> {
            match std::mem::take(self) {
                Self::$variant(value) => Some(value),
                other => {
                    *self = other;
                    None
                }
            }
        }
    };
}

impl crate::mode::HostedHelp for Overlay {
    fn snapshot(&self) -> crate::mode::HostedHelpInput {
        let entries = self.entry_capabilities();
        let minor = self.key_mode();
        std::sync::Arc::new(move |keymap, mode, picking| {
            super::help::help_source_for(keymap, mode, entries, minor, picking)
        })
    }
}

impl Overlay {
    pub(super) fn background_work_mut(&mut self) -> Option<&mut dyn BackgroundWork> {
        match self {
            Self::Zoxide(menu) => Some(menu.as_mut()),
            _ => None,
        }
    }
    pub(super) fn entry_capabilities(&self) -> Option<super::entry_view::EntryCapabilities> {
        match self {
            Self::Zoxide(menu) => Some(menu.capabilities()),
            _ => None,
        }
    }
    pub(super) fn entry_host_mut(&mut self) -> Option<&mut dyn EntryHost> {
        self.background_work_mut()?.entry_host()
    }

    /// Menus that retain their origin while handling the window's input.
    pub(super) fn retains_menu_context(&mut self) -> bool {
        matches!(
            self,
            Self::FilePicker(_) | Self::MarkPicker(_) | Self::CommandPalette(_) | Self::Choice(_)
        ) || self.entry_host_mut().is_some()
    }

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

    take_overlay!(take_text_prompt, TextPrompt, TextPrompt);

    take_overlay!(take_confirmation, Confirm, Confirmation);

    /// The preview of a picker that previews its selection in the window.
    pub(super) fn preview_mut(&mut self) -> Option<&mut Preview> {
        match self {
            Self::FilePicker(picker) => Some(&mut picker.preview),
            Self::MarkPicker(picker) => Some(&mut picker.preview),
            Self::Xref(picker) => Some(&mut picker.preview),
            _ => None,
        }
    }

    take_overlay!(take_file_picker, FilePicker, Box<FilePicker>);

    take_overlay!(take_zoxide, Zoxide, Box<super::zoxide::Menu>);

    take_overlay!(take_mark_picker, MarkPicker, Box<MarkPicker>);

    take_overlay!(take_command_palette, CommandPalette, CommandPalette);

    take_overlay!(take_choice_list, Choice, ChoiceList);

    take_overlay!(take_xref, Xref, Box<XrefPicker>);
}

/// Bring a hosted menu's selection marks (the zoxide menu's) up to the
/// session's selections, as the window's own listing keeps them; true when
/// they changed. Warm, it compares two scalars.
pub(super) fn poll_hosted_selections(runtime: &mut super::frame_state::SessionRuntime) -> bool {
    let Some(host) = runtime.frame.input.overlay.entry_host_mut() else {
        return false;
    };
    let navigation = &mut runtime.navigation;
    host.entries_mut()
        .poll_selection(navigation.primary.selections(&mut navigation.selections))
}

/// A hosted menu refuses, before admission, each command that is not
/// available over it (`Command::available`); typed text always reaches the
/// host.
pub(super) fn hosted_refuses(
    runtime: &super::frame_state::SessionRuntime,
    command: ViewCommand,
) -> bool {
    runtime.frame.input.overlay.entry_capabilities().is_some()
        && command != ViewCommand::InputSelfInsert
        && !command.available(&super::command_context(runtime))
}

/// Route non-key input only when an overlay owns an entry host.
pub(super) fn dispatch_entry_event(
    runtime: &mut super::frame_state::SessionRuntime,
    input: &crossterm::event::Event,
) -> bool {
    use super::keymap::Resolution;
    use crossterm::event::{Event, MouseEventKind};
    if matches!(input, Event::Key(_)) || runtime.frame.input.overlay.entry_host_mut().is_none() {
        return false;
    }
    let paste_admitted = if matches!(input, Event::Paste(_)) {
        let resolution = match runtime.frame.input.keymap.feed_paste() {
            resolution @ Resolution::Command(ViewCommand::InputSelfInsert) => resolution,
            _ => Resolution::Unbound,
        };
        super::interaction_context::resolved_keymap(&runtime.frame.input.keymap);
        super::interaction_context::key_resolution(resolution);
        let owner = runtime.frame.input.overlay.key_mode();
        super::admit_overlay_insertion(runtime, resolution, owner)
    } else {
        false
    };
    let identity = runtime
        .navigation
        .displayed_identity
        .as_ref()
        .and_then(|id| id.runtime());
    if let Some(host) = runtime.frame.input.overlay.entry_host_mut() {
        match input {
            Event::Paste(text) if paste_admitted => host.paste(text),
            Event::Mouse(mouse) => {
                if matches!(
                    mouse.kind,
                    MouseEventKind::Down(_) | MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
                ) {
                    host.revoke_validation();
                }
                if let Some(identity) = identity {
                    super::entry_pointer::dispatch_window(
                        runtime.navigation.major_mode(),
                        host.entries_mut(),
                        &mut runtime.frame.input.keymap,
                        runtime.frame.display.presented,
                        identity,
                        runtime.frame.display.presenter.presented_serial(),
                        *mouse,
                    );
                }
            }
            _ => {}
        }
    }
    true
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
    let mut picker = FilePicker::with_navigation(
        &current.path,
        &recent,
        nav.known_absent(),
        nav.key(),
        context.as_deref(),
        nav.registry.modes.clone(),
    );
    // The picker lists its recent files as last known now; one deleted
    // since drops out when the check's answer arrives.
    nav.check_files(picker.candidate_paths().to_vec());
    picker.adjust_viewport(nav, height);
    picker
}

fn marked_buffer_picker(
    nav: &mut Navigation,
    window_order: &[WindowRef],
    height: usize,
) -> FilePicker {
    let list = nav.buffer_list(window_order.iter().copied());
    // The list shows the last known state now; a deleted unloaded file
    // drops out when the check's answer arrives.
    nav.check_unloaded_files(&list);
    let paths = list.paths();
    let context = nav.filesystem_navigation_context();
    let mut picker = FilePicker::marked_buffers_with_navigation(
        &nav.current_path,
        &paths,
        nav.key(),
        context.as_deref(),
        nav.registry.modes.clone(),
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
            let path = nav.location().path;
            let mode = nav.registry.modes.mode_for(&path);
            Some(Overlay::FileInfo(FileInfo::open(path, selected_id, mode)))
        }
        ViewCommand::LoadTheme | ViewCommand::EnableTheme | ViewCommand::DisableTheme => {
            let purpose = match command {
                ViewCommand::LoadTheme => ThemePurpose::Load,
                ViewCommand::EnableTheme => ThemePurpose::Enable,
                _ => ThemePurpose::Disable,
            };
            Some(
                match theme_picker::open(
                    purpose,
                    crate::tui::theme::faces_file(),
                    crate::tui::theme::stack(),
                ) {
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
mod tests;
