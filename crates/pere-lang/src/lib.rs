//! Peregrine's tree-sitter language modes as one mode package, [`LANG`]:
//! the grammars, tags and locals queries, definition rules, generated
//! highlight matchers and outline walkers of each language. The `pere`
//! binary lists the package; the viewer library names this crate only in
//! its tests, so a language edit rebuilds this crate and relinks the binary.
//!
//! - [`modes`]: the mode descriptors.
//! - `outline`: the outline walkers and Rust's nesting scan.
//! - [`definition_rules`]: each language's `xref-dumb-jump` rules.
//! - `language_server`: the language servers the modes name.
//! - [`ts_highlight`]: the generated highlight matchers.

pub mod definition_rules;
#[cfg(feature = "test-support")]
pub mod language_server;
#[cfg(not(feature = "test-support"))]
mod language_server;
pub mod modes;
#[cfg(feature = "test-support")]
pub mod outline;
#[cfg(not(feature = "test-support"))]
mod outline;
pub mod ts_highlight;

use modes::*;
use pere_core::mode::package::{Interpreter, ModePackage, Rules};
use pere_core::rules::Pattern;

pere_core::package_faces! {
    /// The languages package's faces: its modes' icons in the mode line and their
    /// entries in a directory-mode listing, which inherit the icons' faces.
    pub lang_faces;
    /// The Rust mode icon in the mode line.
    MODELINE_ICON_RUST "mode-line-icon-rust" = own(fg(222, 143, 74));
    /// The JavaScript mode icon in the mode line.
    MODELINE_ICON_JAVASCRIPT "mode-line-icon-javascript" = own(fg(219, 193, 89));
    /// The TypeScript mode icon in the mode line.
    MODELINE_ICON_TYPESCRIPT "mode-line-icon-typescript" = own(fg(90, 153, 215));
    /// The JSON mode icon in the mode line.
    MODELINE_ICON_JSON "mode-line-icon-json" = own(fg(203, 203, 65));
    /// The TOML mode icon in the mode line.
    MODELINE_ICON_TOML "mode-line-icon-toml" = own(fg(156, 66, 33));
    /// The Emacs Lisp mode icon in the mode line.
    MODELINE_ICON_ELISP "mode-line-icon-elisp" = own(fg(157, 116, 198));
    /// The Python mode icon in the mode line.
    MODELINE_ICON_PYTHON "mode-line-icon-python" = own(fg(255, 188, 3));
    /// Go file icon colour.
    MODELINE_ICON_GO "mode-line-icon-go" = own(fg(0, 173, 216));
    /// C file icon colour.
    MODELINE_ICON_C "mode-line-icon-c" = own(fg(89, 158, 255));
    /// Bash file icon colour.
    MODELINE_ICON_BASH "mode-line-icon-bash" = own(fg(77, 90, 94));
    /// Rust files in a directory-mode listing.
    DIRECTORY_ENTRY_RUST "directory-entry-rust" = inherits(Index::MODELINE_ICON_RUST, SAME);
    /// JavaScript files in a directory-mode listing.
    DIRECTORY_ENTRY_JAVASCRIPT "directory-entry-javascript" = inherits(Index::MODELINE_ICON_JAVASCRIPT, SAME);
    /// TypeScript files in a directory-mode listing.
    DIRECTORY_ENTRY_TYPESCRIPT "directory-entry-typescript" = inherits(Index::MODELINE_ICON_TYPESCRIPT, fg_only(220, 120, 130));
    /// JSON files in a directory-mode listing.
    DIRECTORY_ENTRY_JSON "directory-entry-json" = inherits(Index::MODELINE_ICON_JSON, SAME);
    /// TOML files in a directory-mode listing.
    DIRECTORY_ENTRY_TOML "directory-entry-toml" = inherits(Index::MODELINE_ICON_TOML, fg_only(220, 145, 105));
    /// Emacs Lisp files in a directory-mode listing.
    DIRECTORY_ENTRY_ELISP "directory-entry-elisp" = inherits(Index::MODELINE_ICON_ELISP, SAME);
    /// Python files in a directory-mode listing.
    DIRECTORY_ENTRY_PYTHON "directory-entry-python" = inherits(Index::MODELINE_ICON_PYTHON, SAME);
    /// Go file icon colour.
    DIRECTORY_ENTRY_GO "directory-entry-go" = inherits(Index::MODELINE_ICON_GO, SAME);
    /// C file icon colour.
    DIRECTORY_ENTRY_C "directory-entry-c" = inherits(Index::MODELINE_ICON_C, SAME);
    /// Bash file icon colour.
    DIRECTORY_ENTRY_BASH "directory-entry-bash" = inherits(Index::MODELINE_ICON_BASH, fg_only(155, 175, 180));
}

/// The languages package: the tree-sitter languages and the JSON, TOML and
/// Emacs Lisp outlines.
pub static LANG: ModePackage = ModePackage {
    name: "core/lang",
    modes: &[
        &RUST_MODE,
        &PYTHON_MODE,
        &JS_MODE,
        &JS_MODULE_MODE,
        &TYPESCRIPT_MODE,
        &TSX_MODE,
        &GO_MODE,
        &C_MODE,
        &BASH_MODE,
        #[cfg(feature = "lang-sql")]
        &SQL_MODE,
        #[cfg(feature = "lang-haskell")]
        &HASKELL_MODE,
        #[cfg(feature = "lang-lean")]
        &LEAN_MODE,
        #[cfg(feature = "lang-nushell")]
        &NUSHELL_MODE,
        #[cfg(feature = "lang-latex")]
        &LATEX_MODE,
        &JSON_MODE,
        &TOML_MODE,
        &EMACS_LISP_MODE,
        &GO_MODULE_MODE,
        &CYTHON_MODE,
        &SNAKEMAKE_MODE,
        &XONSH_MODE,
    ],
    rules: Rules {
        names: &[
            (Pattern::Name("go.mod"), &GO_MODULE_MODE),
            (Pattern::Name("go.sum"), &GO_MODULE_MODE),
            (Pattern::Name("go.work"), &GO_MODULE_MODE),
            (Pattern::Name("Snakefile"), &SNAKEMAKE_MODE),
            (Pattern::Name(".xonshrc"), &XONSH_MODE),
            (Pattern::Name("wscript"), &PYTHON_MODE),
            (Pattern::Name("SConstruct"), &PYTHON_MODE),
            (Pattern::Name("SConscript"), &PYTHON_MODE),
            (Pattern::Name(".profile"), &BASH_MODE),
            (Pattern::Name(".zprofile"), &BASH_MODE),
            (Pattern::Name(".bash_profile"), &BASH_MODE),
            (Pattern::Name(".bash_history"), &BASH_MODE),
            (Pattern::Name(".bash_login"), &BASH_MODE),
            (Pattern::Name(".bash_logout"), &BASH_MODE),
            (Pattern::Name(".login"), &BASH_MODE),
            (Pattern::Name(".zlogin"), &BASH_MODE),
            (Pattern::Name(".logout"), &BASH_MODE),
            (Pattern::Name(".zlogout"), &BASH_MODE),
            (Pattern::Name(".shrc"), &BASH_MODE),
            (Pattern::Name(".zshrc"), &BASH_MODE),
            (Pattern::Name(".kshrc"), &BASH_MODE),
            (Pattern::Name(".mkshrc"), &BASH_MODE),
            (Pattern::Name(".bashrc"), &BASH_MODE),
            (Pattern::Name(".cshrc"), &BASH_MODE),
            (Pattern::Name(".tcshrc"), &BASH_MODE),
            (Pattern::Name(".esrc"), &BASH_MODE),
            (Pattern::Name("PKGBUILD"), &BASH_MODE),
            (Pattern::Name(".emacs"), &EMACS_LISP_MODE),
            (Pattern::Name("_emacs"), &EMACS_LISP_MODE),
            (Pattern::Name(".gnus"), &EMACS_LISP_MODE),
            (Pattern::Name(".viper"), &EMACS_LISP_MODE),
            (Pattern::Name("Project.ede"), &EMACS_LISP_MODE),
        ],
        path_globs: &[(Pattern::PathGlob("/etc/profile"), &BASH_MODE)],
        extensions: &[
            (Pattern::Extension("rs"), &RUST_MODE),
            (Pattern::Extension("py"), &PYTHON_MODE),
            (Pattern::Extension("pyx"), &CYTHON_MODE),
            (Pattern::Extension("pxd"), &CYTHON_MODE),
            (Pattern::Extension("pxi"), &CYTHON_MODE),
            (Pattern::Extension("smk"), &SNAKEMAKE_MODE),
            (Pattern::Extension("xsh"), &XONSH_MODE),
            (Pattern::Extension("pyi"), &PYTHON_MODE),
            (Pattern::Extension("pyw"), &PYTHON_MODE),
            (Pattern::Extension("pth"), &PYTHON_MODE),
            (Pattern::Extension("js"), &JS_MODE),
            (Pattern::Extension("jsx"), &JS_MODE),
            (Pattern::Extension("cjs"), &JS_MODE),
            (Pattern::Extension("mjs"), &JS_MODULE_MODE),
            (Pattern::Extension("ts"), &TYPESCRIPT_MODE),
            (Pattern::Extension("mts"), &TYPESCRIPT_MODE),
            (Pattern::Extension("cts"), &TYPESCRIPT_MODE),
            (Pattern::Extension("tsx"), &TSX_MODE),
            (Pattern::Extension("go"), &GO_MODE),
            (Pattern::Extension("c"), &C_MODE),
            (Pattern::Extension("h"), &C_MODE),
            (Pattern::Extension("i"), &C_MODE),
            (Pattern::Extension("xs"), &C_MODE),
            (Pattern::Extension("sh"), &BASH_MODE),
            (Pattern::Extension("bash"), &BASH_MODE),
            (Pattern::Extension("zsh"), &BASH_MODE),
            (Pattern::Extension("ksh"), &BASH_MODE),
            (Pattern::Extension("csh"), &BASH_MODE),
            (Pattern::Extension("shar"), &BASH_MODE),
            (Pattern::Extension("spec"), &BASH_MODE),
            (Pattern::Extension("mspec"), &BASH_MODE),
            #[cfg(feature = "lang-sql")]
            (Pattern::Extension("sql"), &SQL_MODE),
            #[cfg(feature = "lang-haskell")]
            (Pattern::Extension("hs"), &HASKELL_MODE),
            #[cfg(feature = "lang-haskell")]
            (Pattern::Extension("hs-boot"), &HASKELL_MODE),
            #[cfg(feature = "lang-lean")]
            (Pattern::Extension("lean"), &LEAN_MODE),
            #[cfg(feature = "lang-nushell")]
            (Pattern::Extension("nu"), &NUSHELL_MODE),
            #[cfg(feature = "lang-latex")]
            (Pattern::Extension("tex"), &LATEX_MODE),
            #[cfg(feature = "lang-latex")]
            (Pattern::Extension("sty"), &LATEX_MODE),
            #[cfg(feature = "lang-latex")]
            (Pattern::Extension("cls"), &LATEX_MODE),
            #[cfg(feature = "lang-latex")]
            (Pattern::Extension("ltx"), &LATEX_MODE),
            #[cfg(feature = "lang-latex")]
            (Pattern::Extension("ins"), &LATEX_MODE),
            #[cfg(feature = "lang-latex")]
            (Pattern::Extension("dtx"), &LATEX_MODE),
            #[cfg(feature = "lang-latex")]
            (Pattern::Extension("clo"), &LATEX_MODE),
            #[cfg(feature = "lang-latex")]
            (Pattern::Extension("bbl"), &LATEX_MODE),
            (Pattern::Extension("json"), &JSON_MODE),
            (Pattern::Extension("jsonc"), &JSON_MODE),
            (Pattern::Extension("toml"), &TOML_MODE),
            (Pattern::Extension("el"), &EMACS_LISP_MODE),
            (Pattern::Extension("eld"), &EMACS_LISP_MODE),
            (Pattern::Extension("gyp"), &PYTHON_MODE),
            (Pattern::Extension("gypi"), &PYTHON_MODE),
            (Pattern::Extension("vpy"), &PYTHON_MODE),
            (Pattern::Extension("ipynb"), &JSON_MODE),
        ],
        ..Rules::NONE
    },
    mime_types: &[
        ("text/x-rust", &RUST_MODE),
        ("text/rust", &RUST_MODE),
        ("text/x-python", &PYTHON_MODE),
        ("text/python", &PYTHON_MODE),
        ("application/x-python", &PYTHON_MODE),
        ("text/javascript", &JS_MODE),
        ("application/javascript", &JS_MODE),
        ("text/x-javascript", &JS_MODE),
        ("text/typescript", &TYPESCRIPT_MODE),
        ("application/typescript", &TYPESCRIPT_MODE),
        ("text/x-typescript", &TYPESCRIPT_MODE),
        ("text/x-go", &GO_MODE),
        ("text/go", &GO_MODE),
        ("application/json", &JSON_MODE),
        ("text/json", &JSON_MODE),
        ("application/toml", &TOML_MODE),
        ("text/x-toml", &TOML_MODE),
        ("text/x-emacs-lisp", &EMACS_LISP_MODE),
        ("text/x-elisp", &EMACS_LISP_MODE),
        ("application/x-elisp", &EMACS_LISP_MODE),
    ],
    interpreters: &[
        Interpreter {
            name: "python",
            versioned: true,
            mode: &PYTHON_MODE,
        },
        Interpreter::exact("uv", &PYTHON_MODE),
        Interpreter::exact("sh", &BASH_MODE),
        Interpreter::exact("sh5", &BASH_MODE),
        Interpreter::exact("bash", &BASH_MODE),
        Interpreter::exact("bash2", &BASH_MODE),
        Interpreter::exact("rbash", &BASH_MODE),
        Interpreter::exact("dash", &BASH_MODE),
        Interpreter::exact("ash", &BASH_MODE),
        Interpreter::exact("csh", &BASH_MODE),
        Interpreter::exact("jsh", &BASH_MODE),
        Interpreter::exact("ksh", &BASH_MODE),
        Interpreter::exact("wsh", &BASH_MODE),
        Interpreter::exact("zsh", &BASH_MODE),
        Interpreter::exact("mksh", &BASH_MODE),
        Interpreter::exact("dtksh", &BASH_MODE),
        Interpreter::exact("pdksh", &BASH_MODE),
        Interpreter::exact("wksh", &BASH_MODE),
        Interpreter::exact("es", &BASH_MODE),
        Interpreter::exact("tcsh", &BASH_MODE),
        Interpreter::exact("itcsh", &BASH_MODE),
        Interpreter::exact("oash", &BASH_MODE),
        Interpreter::exact("rc", &BASH_MODE),
        Interpreter::exact("rpm", &BASH_MODE),
        Interpreter::exact("node", &JS_MODE),
        Interpreter::exact("nodejs", &JS_MODE),
        Interpreter::exact("gjs", &JS_MODE),
        Interpreter::exact("rhino", &JS_MODE),
        Interpreter::exact("emacs", &EMACS_LISP_MODE),
        #[cfg(feature = "lang-nushell")]
        Interpreter::exact("nu", &NUSHELL_MODE),
    ],
    aliases: &[
        ("sh", &BASH_MODE),
        ("sh-mode", &BASH_MODE),
        ("shell", &BASH_MODE),
        ("shell-mode", &BASH_MODE),
    ],
    faces: &lang_faces::FACES,
    ..ModePackage::EMPTY
};
