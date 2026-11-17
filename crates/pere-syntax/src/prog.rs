//! The two ancestors of every file mode, as in Emacs: `fundamental-mode`
//! (raw text with the window keys) and `prog-mode` (raw text as a program),
//! with the faces of the icon they share and the `core/prog` package that
//! lists them and claims the fallback role.

use pere_core::command_name::{CommandRef, KeyBinding, Name};
use pere_core::mode::package::{ModePackage, Roles};
use pere_core::mode::{CommentLinks, Icon, MajorMode, RowProjection};

pere_core::package_faces! {
    /// The prog package's faces: the icons, in the mode line and in a
    /// directory-mode listing, that modes of more than one package share:
    /// the icon of every mode that has none of its own, and the Python and Go
    /// icons, which the base package's Python dialects and Go module files
    /// borrow from the language modes.
    pub prog_faces;
    /// Every other mode's icon in the mode line.
    MODELINE_ICON_OTHER "mode-line-icon-other" = own(fg(164, 164, 164));
    /// The Python mode icon in the mode line.
    MODELINE_ICON_PYTHON "mode-line-icon-python" = own(fg(255, 188, 3));
    /// Go file icon colour.
    MODELINE_ICON_GO "mode-line-icon-go" = own(fg(0, 173, 216));
    /// Other files in a directory-mode listing.
    DIRECTORY_ENTRY_OTHER "directory-entry-other" = inherits(Index::MODELINE_ICON_OTHER, SAME);
    /// Python files in a directory-mode listing.
    DIRECTORY_ENTRY_PYTHON "directory-entry-python" = inherits(Index::MODELINE_ICON_PYTHON, SAME);
    /// Go file icon colour.
    DIRECTORY_ENTRY_GO "directory-entry-go" = inherits(Index::MODELINE_ICON_GO, SAME);
}

use prog_faces::{DIRECTORY_ENTRY_OTHER, MODELINE_ICON_OTHER};

/// A command in the `core` namespace, for the window keys.
const fn core(local: &'static str) -> CommandRef {
    CommandRef::new(Name::core(local))
}

/// The window keys every buffer has: `fundamental-mode`'s map.
pub static WINDOW_KEYS: &[KeyBinding] = &[
    ("ESC", core("menu-cancel")),
    ("C-g", core("menu-cancel")),
    ("RET", core("org-enter")),
    ("t", core("toggle-tree")),
    ("T", core("tree-hide")),
    ("r", core("consult-mark-ring")),
    ("b", core("pop-to-mark-command")),
    ("[", core("previous-buffer")),
    ("]", core("next-buffer")),
    ("z", core("outline-narrow-to-subtree-toggle")),
    ("w", core("widen")),
    ("l", core("outline-forward-same-level")),
    ("n", core("outline-forward-same-level")),
    ("h", core("outline-backward-same-level")),
    ("p", core("outline-backward-same-level")),
    ("u", core("outline-up-heading")),
    ("/", core("isearch-forward")),
    ("C-s", core("isearch-forward")),
    ("C-r", core("isearch-backward")),
    ("C-l", core("recenter-or-reload")),
    ("SPC", core("scroll-up-command")),
    ("<home>", core("beginning-of-buffer")),
    ("<end>", core("end-of-buffer")),
    ("G", core("end-of-buffer")),
    ("<down>", core("next-line")),
    ("<up>", core("previous-line")),
    ("<next>", core("scroll-up-half-command")),
    ("<prior>", core("scroll-down-half-command")),
    ("k", core("next-line")),
    ("j", core("previous-line")),
    ("M-t", core("consult-outline")),
    ("M-<right>", core("fold-children")),
    ("M-<left>", core("unfold-children")),
];

/// Comments that start with `#`, `/*`, `*` or `//` (not a URL's `://`).
pub struct CommonCommentLinks;
impl CommentLinks for CommonCommentLinks {
    fn comment_start(&self, text: &str) -> Option<usize> {
        let indent = text.len() - text.trim_start().len();
        let trimmed = &text[indent..];
        if trimmed.starts_with('#') || trimmed.starts_with("/*") || trimmed.starts_with('*') {
            return Some(indent);
        }
        let mut from = 0;
        while let Some(relative) = text[from..].find("//") {
            let start = from + relative;
            if !text[..start].ends_with(':') {
                return Some(start);
            }
            from = start + 2;
        }
        None
    }
}

/// Rows that wrap when the user turns wrapping on.
pub struct WrappedRows;
impl RowProjection for WrappedRows {
    fn configurable_wrap(&self) -> bool {
        true
    }
}

/// Raw text: the root of every file mode and the fallback.
pub static FUNDAMENTAL_MODE: MajorMode = MajorMode {
    name: Name::core("fundamental-mode"),
    label: "Fundamental",
    doc: Some("Raw text, with optional project tags lookup"),
    weak_content_detection: true,
    row_projection: Some(&WrappedRows),
    keys: WINDOW_KEYS,
    icon: Some(Icon {
        glyph: "",
        face: MODELINE_ICON_OTHER,

        listing: DIRECTORY_ENTRY_OTHER,
    }),
    ..MajorMode::BASE
};

/// Raw text as a program: the parent of every programming language mode.
pub static PROG_MODE: MajorMode = MajorMode {
    name: Name::core("prog-mode"),
    label: "Prog",
    doc: Some("Raw text as a program in no particular language"),
    row_projection: Some(&WrappedRows),
    parent: Some(&FUNDAMENTAL_MODE),
    comment_links: Some(&CommonCommentLinks),
    ..MajorMode::BASE
};

/// The prog package: `fundamental-mode`, the fallback, and `prog-mode`.
pub static PROG: ModePackage = ModePackage {
    name: "core/prog",
    modes: &[&FUNDAMENTAL_MODE, &PROG_MODE],
    roles: Roles {
        fallback: Some(&FUNDAMENTAL_MODE),
        ..Roles::NONE
    },
    faces: &prog_faces::FACES,
    ..ModePackage::EMPTY
};
