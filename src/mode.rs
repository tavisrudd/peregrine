//! Major modes and the mode loader.
//!
//! Every buffer holds one major mode, a static [`MajorMode`] descriptor like
//! an Emacs mode symbol with its properties: a name, a parent, and optional
//! capability slots. Each slot is a reference to one small trait with
//! default methods, implemented by a stateless type that only answers
//! questions about text it is given; per-buffer state stays in the buffer.
//! Asking a mode for a capability walks its parent chain to the first mode
//! that fills the slot, so a derived mode inherits what it does not
//! override, as with `define-derived-mode`.
//!
//! [`mode_for`] is the mode loader, the equivalent of `auto-mode-alist`,
//! and this module is the only code that names file types. Everything else
//! asks the buffer's mode.

use crate::tui::keymap::Command;
use std::{borrow::Cow, fmt, path::Path};

/// A key sequence in Emacs notation and the command it runs.
pub(crate) type KeyBinding = (&'static str, Command);

/// One major mode. Modes are compared by identity.
pub(crate) struct MajorMode {
    /// The command name, as `M-x` lists it.
    pub(crate) name: &'static str,
    parent: Option<&'static MajorMode>,
    /// The keys this mode adds to the keys it inherits; a key bound here
    /// shadows the same key in a parent's map.
    pub(crate) keys: &'static [KeyBinding],
    document: Option<&'static dyn Document>,
}

impl MajorMode {
    /// A mode with no capabilities of its own, for struct update syntax.
    const BASE: Self = Self {
        name: "",
        parent: None,
        keys: &[],
        document: None,
    };

    /// This mode, then its parent, up to `fundamental-mode`.
    fn lineage(&'static self) -> impl Iterator<Item = &'static MajorMode> {
        std::iter::successors(Some(self), |mode| mode.parent)
    }

    /// This mode, then each mode it derives from, as the keymap searches
    /// their maps.
    pub(crate) fn lineage_names(&'static self) -> impl Iterator<Item = &'static str> {
        self.lineage().map(|mode| mode.name)
    }

    /// Whether this mode is `ancestor` or derives from it.
    pub(crate) fn derives_from(&'static self, ancestor: &'static MajorMode) -> bool {
        self.lineage().any(|mode| mode == ancestor)
    }

    /// How the buffer's text becomes an outline document, for modes whose
    /// buffers show as a document. A mode without it shows its raw text in
    /// the source view.
    pub(crate) fn document(&'static self) -> Option<&'static dyn Document> {
        self.lineage().find_map(|mode| mode.document)
    }

    /// The text the outline renderer reads for `source`: the document
    /// capability's projection, or the text itself.
    pub(crate) fn prepare<'a>(&'static self, source: &'a str, path: Option<&Path>) -> Cow<'a, str> {
        self.document().map_or(Cow::Borrowed(source), |document| {
            document.prepare(source, path)
        })
    }

    /// The static `--print` rendering of prepared text: a title header and
    /// the body, in this mode's paragraph layout.
    pub(crate) fn render_preview(
        &'static self,
        source: &str,
        path: &Path,
        width: usize,
        color: bool,
    ) -> String {
        let layout = crate::render::ParagraphLayout::for_mode(self);
        crate::render::render_document(source, path, layout, width, color)
    }
}

impl PartialEq for MajorMode {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

impl Eq for MajorMode {}

impl fmt::Debug for MajorMode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.name)
    }
}

/// A mode whose buffers show as an outline document: the text is projected
/// into the Org text the shared renderer reads.
pub(crate) trait Document: Sync {
    /// The projected text. `path`, when known, resolves relative links.
    fn prepare<'a>(&self, source: &'a str, _path: Option<&Path>) -> Cow<'a, str> {
        Cow::Borrowed(source)
    }

    /// Whether paragraphs follow Markdown rules (list markers, hard
    /// breaks, prose escapes) rather than Org's.
    fn markdown_dialect(&self) -> bool {
        false
    }

    /// The fill column paragraphs wrap at.
    fn fill_column(&self, columns: crate::render::FillColumns) -> usize {
        columns.org
    }
}

/// The window keys every buffer has: `fundamental-mode`'s map.
static WINDOW_KEYS: &[KeyBinding] = &[
    ("t", Command::ToggleTree),
    ("r", Command::ShowMarks),
    ("b", Command::PopMark),
    ("[", Command::PreviousBuffer),
    ("]", Command::NextBuffer),
    ("z", Command::NarrowToSubtree),
    ("w", Command::Widen),
    ("l", Command::NextSibling),
    ("n", Command::NextSibling),
    ("h", Command::PreviousSibling),
    ("p", Command::PreviousSibling),
    ("u", Command::UpHeading),
    ("/", Command::IsearchForward),
    ("C-s", Command::IsearchForward),
    ("C-r", Command::IsearchReverse),
    ("C-l", Command::Recenter),
    ("SPC", Command::PageDown),
    ("<down>", Command::LineDown),
    ("<up>", Command::LineUp),
    ("<next>", Command::HalfPageDown),
    ("<prior>", Command::HalfPageUp),
    ("k", Command::LineDown),
    ("j", Command::LineUp),
    ("M-t", Command::SearchHeadings),
    ("M-<right>", Command::FoldChildren),
    ("M-<left>", Command::UnfoldChildren),
];

/// The outline keys of a document mode: headings, items and folds.
static OUTLINE_KEYS: &[KeyBinding] = &[
    ("TAB", Command::NextHeading),
    ("<backtab>", Command::PreviousHeading),
    ("S-<backtab>", Command::PreviousHeading),
    ("k", Command::NextItem),
    ("j", Command::PreviousItem),
    ("RET", Command::ToggleFold),
    ("<left>", Command::FoldEntry),
    ("<right>", Command::UnfoldEntry),
    ("d", Command::ToggleDrawers),
    ("?", Command::ToggleHelp),
];

/// `*log*` closes like a menu, besides `q`.
static LOG_KEYS: &[KeyBinding] = &[("ESC", Command::CloseFile), ("C-g", Command::CloseFile)];

pub(crate) static FUNDAMENTAL_MODE: MajorMode = MajorMode {
    name: "fundamental-mode",
    keys: WINDOW_KEYS,
    ..MajorMode::BASE
};

pub(crate) static TEXT_MODE: MajorMode = MajorMode {
    name: "text-mode",
    parent: Some(&FUNDAMENTAL_MODE),
    ..MajorMode::BASE
};

pub(crate) static ORG_MODE: MajorMode = MajorMode {
    name: "org-mode",
    parent: Some(&TEXT_MODE),
    keys: OUTLINE_KEYS,
    document: Some(&crate::document::OrgDocument),
};

pub(crate) static MARKDOWN_MODE: MajorMode = MajorMode {
    name: "markdown-mode",
    parent: Some(&TEXT_MODE),
    keys: OUTLINE_KEYS,
    document: Some(&crate::document::MarkdownDocument),
};

pub(crate) static PROG_MODE: MajorMode = MajorMode {
    name: "prog-mode",
    parent: Some(&FUNDAMENTAL_MODE),
    ..MajorMode::BASE
};

pub(crate) static RUST_MODE: MajorMode = MajorMode {
    name: "rust-mode",
    parent: Some(&PROG_MODE),
    ..MajorMode::BASE
};

pub(crate) static PYTHON_MODE: MajorMode = MajorMode {
    name: "python-mode",
    parent: Some(&PROG_MODE),
    ..MajorMode::BASE
};

pub(crate) static JS_MODE: MajorMode = MajorMode {
    name: "js-mode",
    parent: Some(&PROG_MODE),
    ..MajorMode::BASE
};

/// JavaScript modules, which differ from `js-mode` only in highlighting.
pub(crate) static JS_MODULE_MODE: MajorMode = MajorMode {
    name: "js-module-mode",
    parent: Some(&JS_MODE),
    ..MajorMode::BASE
};

pub(crate) static TYPESCRIPT_MODE: MajorMode = MajorMode {
    name: "typescript-mode",
    parent: Some(&PROG_MODE),
    ..MajorMode::BASE
};

pub(crate) static TSX_MODE: MajorMode = MajorMode {
    name: "tsx-mode",
    parent: Some(&TYPESCRIPT_MODE),
    ..MajorMode::BASE
};

pub(crate) static GO_MODE: MajorMode = MajorMode {
    name: "go-mode",
    parent: Some(&PROG_MODE),
    ..MajorMode::BASE
};

pub(crate) static JSON_MODE: MajorMode = MajorMode {
    name: "json-mode",
    parent: Some(&PROG_MODE),
    ..MajorMode::BASE
};

pub(crate) static TOML_MODE: MajorMode = MajorMode {
    name: "toml-mode",
    parent: Some(&PROG_MODE),
    ..MajorMode::BASE
};

pub(crate) static EMACS_LISP_MODE: MajorMode = MajorMode {
    name: "emacs-lisp-mode",
    parent: Some(&PROG_MODE),
    ..MajorMode::BASE
};

/// Buffers the session makes rather than files the user edits.
pub(crate) static SPECIAL_MODE: MajorMode = MajorMode {
    name: "special-mode",
    parent: Some(&FUNDAMENTAL_MODE),
    ..MajorMode::BASE
};

/// `*log*`: the session's messages as Org text.
pub(crate) static LOG_MODE: MajorMode = MajorMode {
    name: "log-mode",
    parent: Some(&ORG_MODE),
    keys: LOG_KEYS,
    ..MajorMode::BASE
};

/// `*files*`: the directory launcher behind the file picker.
pub(crate) static FILES_MODE: MajorMode = MajorMode {
    name: "files-mode",
    parent: Some(&ORG_MODE),
    ..MajorMode::BASE
};

/// A commit shown through `git show`.
pub(crate) static GIT_SHOW_MODE: MajorMode = MajorMode {
    name: "git-show-mode",
    parent: Some(&SPECIAL_MODE),
    ..MajorMode::BASE
};

/// Every major mode, as the keymap binds their maps.
pub(crate) static MODES: &[&MajorMode] = &[
    &FUNDAMENTAL_MODE,
    &TEXT_MODE,
    &ORG_MODE,
    &MARKDOWN_MODE,
    &PROG_MODE,
    &RUST_MODE,
    &PYTHON_MODE,
    &JS_MODE,
    &JS_MODULE_MODE,
    &TYPESCRIPT_MODE,
    &TSX_MODE,
    &GO_MODE,
    &JSON_MODE,
    &TOML_MODE,
    &EMACS_LISP_MODE,
    &SPECIAL_MODE,
    &LOG_MODE,
    &FILES_MODE,
    &GIT_SHOW_MODE,
];

/// The virtual path of the `*log*` buffer.
pub(crate) const LOG_PATH: &str = "*log*.org";

/// The file name of the directory launcher's buffer, in the directory it
/// lists.
pub(crate) const LAUNCHER_NAME: &str = "*files*.org";

/// What a file type rule matches.
enum Pattern {
    /// The whole path, for a virtual buffer.
    Path(&'static str),
    /// The file name.
    Name(&'static str),
    /// The extension, ignoring case.
    Extension(&'static str),
    /// A commit's virtual path (see [`crate::document::git_show_location`]).
    Commit,
}

/// The file type rules, like Emacs's `auto-mode-alist`: the first match
/// picks the mode, and a path no rule matches gets `fundamental-mode`.
static RULES: &[(Pattern, &MajorMode)] = &[
    (Pattern::Path(LOG_PATH), &LOG_MODE),
    (Pattern::Name(LAUNCHER_NAME), &FILES_MODE),
    (Pattern::Commit, &GIT_SHOW_MODE),
    (Pattern::Extension("org"), &ORG_MODE),
    (Pattern::Extension("org_archive"), &ORG_MODE),
    (Pattern::Extension("md"), &MARKDOWN_MODE),
    (Pattern::Extension("markdown"), &MARKDOWN_MODE),
    (Pattern::Extension("txt"), &TEXT_MODE),
    (Pattern::Extension("rs"), &RUST_MODE),
    (Pattern::Extension("py"), &PYTHON_MODE),
    (Pattern::Extension("js"), &JS_MODE),
    (Pattern::Extension("jsx"), &JS_MODE),
    (Pattern::Extension("cjs"), &JS_MODE),
    (Pattern::Extension("mjs"), &JS_MODULE_MODE),
    (Pattern::Extension("ts"), &TYPESCRIPT_MODE),
    (Pattern::Extension("mts"), &TYPESCRIPT_MODE),
    (Pattern::Extension("cts"), &TYPESCRIPT_MODE),
    (Pattern::Extension("tsx"), &TSX_MODE),
    (Pattern::Extension("go"), &GO_MODE),
    (Pattern::Extension("json"), &JSON_MODE),
    (Pattern::Extension("jsonc"), &JSON_MODE),
    (Pattern::Extension("toml"), &TOML_MODE),
    (Pattern::Extension("el"), &EMACS_LISP_MODE),
];

impl Pattern {
    fn matches(&self, path: &Path) -> bool {
        match self {
            Self::Path(virtual_path) => path == Path::new(virtual_path),
            Self::Name(name) => path.file_name().is_some_and(|file| file == *name),
            Self::Extension(extension) => path
                .extension()
                .and_then(|found| found.to_str())
                .is_some_and(|found| found.eq_ignore_ascii_case(extension)),
            Self::Commit => crate::document::git_show_location(path).is_some(),
        }
    }
}

/// The major mode a buffer visiting `path` starts in.
pub(crate) fn mode_for(path: &Path) -> &'static MajorMode {
    RULES
        .iter()
        .find(|(pattern, _)| pattern.matches(path))
        .map_or(&FUNDAMENTAL_MODE, |(_, mode)| *mode)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loader_picks_modes_from_file_type_rules() {
        for (path, mode) in [
            ("note.org", &ORG_MODE),
            ("NOTE.ORG", &ORG_MODE),
            ("old.org_archive", &ORG_MODE),
            ("README.md", &MARKDOWN_MODE),
            ("notes.markdown", &MARKDOWN_MODE),
            ("notes.txt", &TEXT_MODE),
            ("src/main.rs", &RUST_MODE),
            ("tool.py", &PYTHON_MODE),
            ("app.js", &JS_MODE),
            ("app.cjs", &JS_MODE),
            ("app.jsx", &JS_MODE),
            ("app.mjs", &JS_MODULE_MODE),
            ("app.ts", &TYPESCRIPT_MODE),
            ("app.mts", &TYPESCRIPT_MODE),
            ("app.cts", &TYPESCRIPT_MODE),
            ("app.tsx", &TSX_MODE),
            ("main.go", &GO_MODE),
            ("data.json", &JSON_MODE),
            ("data.jsonc", &JSON_MODE),
            ("Cargo.toml", &TOML_MODE),
            ("init.el", &EMACS_LISP_MODE),
            ("Makefile", &FUNDAMENTAL_MODE),
            ("flake.nix", &FUNDAMENTAL_MODE),
            (LOG_PATH, &LOG_MODE),
            ("/tmp/dir/*files*.org", &FILES_MODE),
            ("/repo/.git/org-view-commit/abc1234", &GIT_SHOW_MODE),
        ] {
            assert_eq!(mode_for(Path::new(path)), mode, "{path}");
        }
    }

    #[test]
    fn capabilities_are_inherited_along_the_parent_chain() {
        assert!(LOG_MODE.derives_from(&ORG_MODE));
        assert!(LOG_MODE.derives_from(&FUNDAMENTAL_MODE));
        assert!(!ORG_MODE.derives_from(&PROG_MODE));
        assert!(LOG_MODE.document().is_some());
        assert!(FILES_MODE.document().is_some());
        assert!(TEXT_MODE.document().is_none());
        assert!(RUST_MODE.document().is_none());
        assert!(GIT_SHOW_MODE.document().is_none());
        assert_eq!(RUST_MODE.prepare("fn main() {}", None), "fn main() {}");
        assert_eq!(
            LOG_MODE.lineage_names().collect::<Vec<_>>(),
            ["log-mode", "org-mode", "text-mode", "fundamental-mode"]
        );
    }

    #[test]
    fn every_mode_is_registered_once_with_a_unique_name() {
        for (index, mode) in MODES.iter().enumerate() {
            assert!(
                MODES[index + 1..]
                    .iter()
                    .all(|other| other.name != mode.name),
                "{mode:?}"
            );
            assert!(mode.derives_from(&FUNDAMENTAL_MODE), "{mode:?}");
        }
        for (_, mode) in RULES {
            assert!(MODES.contains(mode), "{mode:?}");
        }
    }
}
