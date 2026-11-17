//! Minor modes: keymaps and command sets a window switches on and off over
//! its major mode, as Emacs's `define-minor-mode` records them.

use crate::command_name::{KeyBinding, Name, NameDisplay, Requirement};

/// One minor mode: a name and the keys its map binds, as plain data. A
/// package lists its records ([`super::ModePackage::minor_modes`]); the
/// viewer binds the keys into the mode's own map. The commands a mode owns
/// are not listed here: each names its owner
/// ([`crate::command_effect::NativeCommand::owner`]), the one declaration
/// of ownership, and the viewer derives a mode's commands from those names.
/// Records compare by identity. A minor mode does not derive from another.
pub struct MinorMode {
    /// The mode's name, qualified by its namespace (`core/survey-mode`).
    /// A command it owns is named `<ns>/<mode>-<cmd>`, the mode's name
    /// without `-mode`.
    pub name: Name,
    /// What `M-x` says the mode is for. A mode with a doc is a command that
    /// switches it on and off in the selected window; one without is
    /// switched only by the viewer, as a picker's mode is.
    pub doc: Option<&'static str>,
    /// The keys the mode's map binds.
    pub keys: &'static [KeyBinding],
    /// The mode's map shadows every map after it: a key it does not bind
    /// reaches no later map, as a minibuffer's does not.
    pub exclusive: bool,
    /// The mode belongs to a buffer, not a window, as an Emacs minor mode
    /// does: it is offered only in the buffers of a major mode that lists it
    /// ([`super::MajorMode::minor_modes`]), its toggle switches it for every
    /// window showing the buffer, and the toggle is that major mode's
    /// command rather than a global one.
    pub buffer_local: bool,
    /// Whether a buffer-local mode starts on in a buffer whose text is
    /// `text`, as a file's `#+pere_survey: t` asks for survey mode.
    pub starts_on: Option<fn(&str) -> bool>,
    /// What a buffer-local mode's toggle needs besides the buffer offering
    /// it; with the mode on, the toggle is offered regardless, so it can be
    /// switched off.
    pub requires: &'static [Requirement],
    /// The `*help*` area of the mode's commands: its title and introduction.
    pub help: Option<(&'static str, &'static str)>,
    /// Appended to the echo when a buffer-local mode switches on: what its
    /// keys do.
    pub hint: Option<&'static str>,
    /// The modeline's lighter for a buffer-local mode that is on, from the
    /// buffer's text (empty when the buffer does not show a whole file).
    pub lighter: Option<fn(&str) -> String>,
}

impl MinorMode {
    /// A mode with no keys or commands, for struct update syntax.
    pub const BASE: Self = Self {
        name: Name::core(""),
        doc: None,
        keys: &[],
        exclusive: false,
        buffer_local: false,
        starts_on: None,
        requires: &[],
        help: None,
        hint: None,
        lighter: None,
    };

    /// The part of its commands' names that says where they belong: the
    /// local name without `-mode` (`find-file` in `core/find-file-toggle-root`).
    pub fn stem(&self) -> &'static str {
        let local = self.name.local;
        local.trim_suffix("-mode")
    }
}

impl PartialEq for MinorMode {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

impl Eq for MinorMode {}

impl std::hash::Hash for MinorMode {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        std::ptr::hash(self, state);
    }
}

impl std::fmt::Debug for MinorMode {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.name.render(NameDisplay::Qualified))
    }
}

#[cfg(test)]
mod tests;
