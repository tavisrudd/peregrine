//! The viewer's built-in minor modes as records: the pickers, searches,
//! the tree, the minibuffer and the buffer-local modes. Each [`Mode`] handle
//! names one record, and [`Mode::builtin_commands`] the built-in commands
//! the mode registers, which the registry resolves through the session's
//! name index. Some commands named after a built-in mode belong to a major
//! mode (`core/picker-accept`), so these lists, not the names, say what a
//! built-in mode registers. Their
//! keys stay bound by [`super::Keymap::document_defaults`], which also sets
//! the typing fallbacks, pointer areas and page bursts records cannot say.

use super::Mode;
use crate::command_name::Name;
use pere_core::mode::MinorMode;

macro_rules! records {
    ($($handle:ident $record:ident $name:literal $(exclusive $exclusive:literal)? [$($command:literal),* $(,)?])*) => {
        $(static $record: MinorMode = MinorMode {
            name: Name::core($name),
            $(exclusive: $exclusive,)?
            ..MinorMode::BASE
        };)*

        impl Mode {
            /// The record this handle names.
            pub(crate) fn record(self) -> &'static MinorMode {
                match self {
                    $(Self::$handle => &$record,)*
                    Self::Record(record) => record,
                }
            }

            /// The built-in commands a built-in mode registers; none for a
            /// package's or an extension's mode, whose commands name it.
            pub(in crate::tui) fn builtin_commands(self) -> &'static [Name] {
                match self {
                    $(Self::$handle => {
                        const NAMES: &[Name] = &[$(Name::core($command)),*];
                        NAMES
                    })*
                    Self::Record(_) => &[],
                }
            }
        }

        /// Every built-in minor mode, for enumerating every registrar.
        pub(in crate::tui) const BUILTIN: &[Mode] = &[$(Mode::$handle),*];
    };
}

records! {
    Tree TREE "tree-mode" ["tree-leave", "tree-accept"]
    Picker PICKER "picker-mode" [
        "picker-collect-file", "picker-clear-selection", "picker-review-selection",
        "picker-browse",
    ]
    EntrySearch ENTRY_SEARCH "directory-search-mode" [
        "directory-search-select-or-accept-row", "directory-search-root-click",
        "directory-search-root-hover", "directory-search-preview-click",
        "directory-search-preview-hover", "directory-search-toggle-root",
        "directory-search-content-scope", "directory-search-content-view",
        "directory-search-cycle-entry-kinds",
    ]
    // The zoxide menu hosts directory entries over any buffer.
    Zoxide ZOXIDE "zoxide-mode" [
        "zoxide-toggle-projects", "zoxide-open-listing", "zoxide-select-row", "directory-search",
        "directory-next-match", "directory-previous-match", "directory-parent",
        "directory-refresh", "directory-toggle-hidden", "directory-toggle-ignore",
        "directory-search-content-scope", "directory-search-content-view",
    ]
    Isearch ISEARCH "isearch-mode" ["isearch-complete-word"]
    HeadingSearch HEADING_SEARCH "heading-search-mode" []
    TreeSearch TREE_SEARCH "tree-search-mode" []
    MarkSearch MARK_SEARCH "mark-search-mode" []
    FindFile FIND_FILE "find-file-mode" [
        "find-file-parent-directory", "find-file-child-directory", "find-file-file-directory",
        "find-file-toggle-root", "find-file-toggle-hidden", "find-file-previous-root",
        "find-file-next-root",
    ]
    BufferSearch BUFFER_SEARCH "buffer-search-mode" []
    CommandPalette COMMAND_PALETTE "command-palette-mode" []
    Xref XREF "xref-mode" []
    ChoiceList CHOICE_LIST "choice-list-mode" []
    WhichKey WHICH_KEY "which-key-mode" [
        "which-key-previous-page", "which-key-next-page", "which-key-help",
    ]
    Minibuffer MINIBUFFER "minibuffer-mode" exclusive true [
        "minibuffer-self-insert", "minibuffer-start-of-input", "minibuffer-end-of-input",
        "minibuffer-backward-char", "minibuffer-forward-char", "minibuffer-backward-word",
        "minibuffer-forward-word", "minibuffer-kill-word", "minibuffer-capitalize-word",
        "minibuffer-downcase-word", "minibuffer-upcase-word", "minibuffer-kill-line",
        "minibuffer-clear", "minibuffer-backward-kill-word", "minibuffer-delete-backward-char",
        "minibuffer-delete-forward-char", "minibuffer-preview-scroll-up",
        "minibuffer-preview-scroll-down", "minibuffer-preview-open-point",
        "minibuffer-preview-hover", "minibuffer-select-first-result",
        "minibuffer-select-last-result",
    ]
    Confirm CONFIRM "confirm-mode" exclusive true ["confirm-yes", "confirm-no"]
    Card CARD "card-mode" []
    Region REGION "region-mode" []
    CompanionPreview COMPANION_PREVIEW "companion-preview-mode" []
}

/// The buffer-local minor modes a buffer offers and the ones it starts
/// with, read once from its major mode and text when it is prepared, so a
/// key reads them without walking the mode's lineage.
#[derive(Clone, Copy, Debug, Default)]
pub(in crate::tui) struct BufferModeDefaults {
    pub offered: super::EnabledModes,
    pub starts_on: super::EnabledModes,
}

impl BufferModeDefaults {
    /// The modes `mode` offers, and which of them `text` turns on.
    pub(in crate::tui) fn of(
        mode: &'static pere_core::mode::MajorMode,
        text: Option<&str>,
    ) -> Self {
        let mut defaults = Self::default();
        for record in mode.offered_minor_modes() {
            let handle = Mode::of(record);
            defaults.offered.insert(handle);
            if let (Some(starts_on), Some(text)) = (record.starts_on, text)
                && starts_on(text)
            {
                defaults.starts_on.insert(handle);
            }
        }
        defaults
    }
}

/// The buffer-local minor modes a user switched on or off, by buffer; a
/// buffer the user never switched follows its [`BufferModeDefaults`]. A
/// killed buffer's entries are dropped with it.
#[derive(Default)]
pub(in crate::tui) struct BufferModeToggles(
    std::collections::HashMap<(super::super::buffer_store::BufferId, Mode), bool>,
);

impl BufferModeToggles {
    /// The modes on in buffer `id`, among the ones `defaults` offers.
    pub(in crate::tui) fn active(
        &self,
        id: Option<super::super::buffer_store::BufferId>,
        defaults: &BufferModeDefaults,
    ) -> super::EnabledModes {
        let mut on = super::EnabledModes::default();
        for mode in defaults.offered.iter() {
            let toggled = id.and_then(|id| self.0.get(&(id, mode)).copied());
            if toggled.unwrap_or(defaults.starts_on.contains(mode)) {
                on.insert(mode);
            }
        }
        on
    }

    /// Record that `mode` is now `on` in buffer `id`.
    pub(in crate::tui) fn set(
        &mut self,
        id: super::super::buffer_store::BufferId,
        mode: Mode,
        on: bool,
    ) {
        self.0.insert((id, mode), on);
    }

    /// Drop a killed buffer's toggles.
    pub(in crate::tui) fn forget_buffer(&mut self, id: super::super::buffer_store::BufferId) {
        self.0.retain(|(buffer, _), _| *buffer != id);
    }

    #[cfg(test)]
    pub(in crate::tui) fn buffers_for_test(&self) -> Vec<super::super::buffer_store::BufferId> {
        self.0.keys().map(|(buffer, _)| *buffer).collect()
    }
}
