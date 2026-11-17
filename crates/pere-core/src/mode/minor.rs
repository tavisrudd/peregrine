//! Minor modes: keymaps and command sets a window switches on and off over
//! its major mode, as Emacs's `define-minor-mode` records them.

use crate::command_name::{KeyBinding, Name, NameDisplay};

/// One minor mode: a name, the keys its map binds and the commands it
/// registers, as plain data. A package lists its records
/// ([`super::ModePackage::minor_modes`]); the viewer resolves the command
/// names through the same index as a major mode's and binds the keys into
/// the mode's own map. Records compare by identity. A minor mode does not
/// derive from another.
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
    /// The qualified names of commands the mode registers besides the ones
    /// it owns: a command whose owner is this mode
    /// ([`crate::command_effect::NativeCommand::owner`]) is registered by it
    /// without being listed.
    pub commands: &'static [Name],
    /// The mode's map shadows every map after it: a key it does not bind
    /// reaches no later map, as a minibuffer's does not.
    pub exclusive: bool,
}

impl MinorMode {
    /// A mode with no keys or commands, for struct update syntax.
    pub const BASE: Self = Self {
        name: Name::core(""),
        doc: None,
        keys: &[],
        commands: &[],
        exclusive: false,
    };

    /// The part of its commands' names that says where they belong: the
    /// local name without `-mode` (`find-file` in `core/find-file-toggle-root`).
    pub fn stem(&self) -> &'static str {
        let local = self.name.local;
        local.strip_suffix("-mode").unwrap_or(local)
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
