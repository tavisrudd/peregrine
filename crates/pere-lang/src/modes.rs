//! The tree-sitter language modes: each language's grammar, tags and locals
//! queries, highlight, outline, definition rules and language server, as
//! static mode descriptors that `prog-mode` is the parent of.

use crate::lang_faces::*;
use crate::language_server::RaMultiplex;
use pere_core::command_name::Name;
use pere_core::mode::{Grammar, Icon, MajorMode};
use pere_syntax::definition_rules::DefinitionRules;
use pere_syntax::highlight::{Highlight, SyntaxHighlight, TreeHighlight};
use pere_syntax::language_server::LanguageServer;
use pere_syntax::locals::LocalsGrammar;
use pere_syntax::outline::{Symbols, TagsOutline, TreeOutline};
use pere_syntax::prog::{FUNDAMENTAL_MODE, PROG_MODE};
use pere_syntax::tags::TagsGrammar;
use pere_syntax::ts_highlight::TreeSitterColour;

/// tree-sitter-rust with the matcher generated from its highlight query and
/// the refinements in `src/ts_highlight/rust.scm` of this crate.
pub static RUST_COLOUR: TreeSitterColour = TreeSitterColour {
    grammar: &RUST_GRAMMAR,
    visit: crate::ts_highlight::rust::visit,
    capture_names: crate::ts_highlight::rust::CAPTURE_NAMES,
};

/// tree-sitter-python with the generated shipped highlight query.
pub static PYTHON_COLOUR: TreeSitterColour = TreeSitterColour {
    grammar: &PYTHON_GRAMMAR,
    visit: crate::ts_highlight::python::visit,
    capture_names: crate::ts_highlight::python::CAPTURE_NAMES,
};

/// tree-sitter-go with the generated shipped highlight query.
pub static GO_COLOUR: TreeSitterColour = TreeSitterColour {
    grammar: &GO_GRAMMAR,
    visit: crate::ts_highlight::go::visit,
    capture_names: crate::ts_highlight::go::CAPTURE_NAMES,
};

/// Emacs Lisp: bat's Lisp syntax, with the whole-file pass.
pub struct ElispHighlight;

impl Highlight for ElispHighlight {
    fn syntax(&self) -> Option<&'static str> {
        Some("Lisp")
    }
    fn full_pass(&self) -> bool {
        true
    }
}

/// JavaScript modules, highlighted with TypeScript's syntax.
pub struct ModuleHighlight;

impl Highlight for ModuleHighlight {
    /// bat's JavaScript (Babel) grammar can panic on valid module input
    /// with unsupported regex subroutine calls. TypeScript's grammar
    /// handles JavaScript modules without putting a failing grammar in the
    /// hot path.
    fn syntax(&self) -> Option<&'static str> {
        Some("TypeScript")
    }
}

/// rust-analyzer through `ra-multiplex`, shared with the user's editor.
pub static RUST_LANGUAGE_SERVER: LanguageServer = LanguageServer {
    language_id: "rust",
    launcher: &RaMultiplex,
};

pub static RUST_LOCALS: LocalsGrammar = LocalsGrammar::new(
    include_str!("locals/rust.scm"),
    &["identifier", "shorthand_field_identifier"],
    &[
        ("tuple_struct_pattern", "type"),
        ("struct_pattern", "type"),
        ("match_pattern", "condition"),
        ("scoped_identifier", "*"),
        ("scoped_type_identifier", "*"),
        ("parameter", "type"),
        ("field_expression", "*"),
        ("call_expression", "*"),
        ("index_expression", "*"),
        ("macro_invocation", "*"),
    ],
    &[
        ("tuple_struct_pattern", "type"),
        ("struct_pattern", "type"),
        ("scoped_identifier", "*"),
        ("scoped_type_identifier", "*"),
        ("macro_invocation", "macro"),
        ("use_declaration", "*"),
        ("use_list", "*"),
        ("use_as_clause", "*"),
    ],
);

pub static PYTHON_LOCALS: LocalsGrammar = LocalsGrammar::new(
    include_str!("locals/python.scm"),
    &["identifier"],
    &[
        ("attribute", "*"),
        ("subscript", "*"),
        ("call", "*"),
        ("default_parameter", "value"),
        ("typed_parameter", "type"),
        ("typed_default_parameter", "type"),
        ("typed_default_parameter", "value"),
    ],
    &[
        ("attribute", "attribute"),
        ("keyword_argument", "name"),
        ("dotted_name", "*"),
        ("aliased_import", "*"),
        ("import_from_statement", "*"),
    ],
);

pub const SCRIPT_BINDINGS: &[&str] = &["identifier", "shorthand_property_identifier_pattern"];

pub const SCRIPT_PATTERN_SKIPS: &[(&str, &str)] = &[
    ("assignment_pattern", "right"),
    ("object_assignment_pattern", "right"),
    ("pair_pattern", "key"),
    ("required_parameter", "type"),
    ("required_parameter", "value"),
    ("optional_parameter", "type"),
    ("optional_parameter", "value"),
    ("member_expression", "*"),
    ("subscript_expression", "*"),
];

pub const SCRIPT_UNSCOPED: &[(&str, &str)] = &[
    ("member_expression", "property"),
    ("import_specifier", "*"),
    ("export_specifier", "*"),
];

pub static JS_LOCALS: LocalsGrammar = LocalsGrammar::new(
    include_str!("locals/javascript.scm"),
    SCRIPT_BINDINGS,
    SCRIPT_PATTERN_SKIPS,
    SCRIPT_UNSCOPED,
);

pub static TYPESCRIPT_LOCALS: LocalsGrammar = LocalsGrammar::new(
    concat!(
        include_str!("locals/javascript.scm"),
        include_str!("locals/typescript.scm")
    ),
    SCRIPT_BINDINGS,
    SCRIPT_PATTERN_SKIPS,
    SCRIPT_UNSCOPED,
);

/// TypeScript's locals compiled for the TSX grammar.
pub static TSX_LOCALS: LocalsGrammar = LocalsGrammar::new(
    concat!(
        include_str!("locals/javascript.scm"),
        include_str!("locals/typescript.scm")
    ),
    SCRIPT_BINDINGS,
    SCRIPT_PATTERN_SKIPS,
    SCRIPT_UNSCOPED,
);

pub static GO_LOCALS: LocalsGrammar = LocalsGrammar::new(
    include_str!("locals/go.scm"),
    &["identifier"],
    &[],
    &[("selector_expression", "field")],
);

pub static ELISP_LOCALS: LocalsGrammar =
    LocalsGrammar::new(include_str!("locals/elisp.scm"), &["symbol"], &[], &[]);

pub static C_LOCALS: LocalsGrammar = LocalsGrammar::new(
    include_str!("locals/c.scm"),
    &["identifier"],
    &[
        ("init_declarator", "value"),
        ("array_declarator", "size"),
        ("function_declarator", "parameters"),
    ],
    &[("field_expression", "field")],
);
pub static BASH_LOCALS: LocalsGrammar = LocalsGrammar::new(
    include_str!("locals/bash.scm"),
    &["variable_name"],
    &[],
    &[],
);
#[cfg(feature = "lang-nushell")]
pub static NUSHELL_LOCALS: LocalsGrammar = LocalsGrammar::new(
    include_str!("locals/nushell.scm"),
    &["identifier", "cmd_identifier"],
    &[],
    &[("decl_use", "*")],
);
#[cfg(feature = "lang-lean")]
pub static LEAN_LOCALS: LocalsGrammar = LocalsGrammar::new(
    include_str!("locals/lean.scm"),
    &["identifier", "escaped_identifier"],
    &[
        ("explicit_binder", "type"),
        ("explicit_binder", "default"),
        ("implicit_binder", "type"),
        ("instance_binder", "type"),
        ("constructor_pattern", "constructor"),
        ("projection", "*"),
    ],
    &[
        ("projection", "name"),
        ("constructor_pattern", "constructor"),
        ("namespace", "name"),
    ],
);

pub static RUST_TAGS: TagsGrammar = TagsGrammar::new(include_str!("tags/rust.scm"));
pub static PYTHON_TAGS: TagsGrammar = TagsGrammar::new(include_str!("tags/python.scm"));
pub static JS_TAGS: TagsGrammar = TagsGrammar::new(include_str!("tags/javascript.scm"));
pub static TYPESCRIPT_TAGS: TagsGrammar = TagsGrammar::new(include_str!("tags/typescript.scm"));
pub static TSX_TAGS: TagsGrammar = TagsGrammar::new(include_str!("tags/typescript.scm"));
pub static GO_TAGS: TagsGrammar = TagsGrammar::new(include_str!("tags/go.scm"));
pub static ELISP_TAGS: TagsGrammar = TagsGrammar::new(include_str!("tags/elisp.scm"));

pub static RUST_GRAMMAR: Grammar = Grammar::new("rust", || tree_sitter_rust::LANGUAGE.into());
pub static RUST_OUTLINE: TreeOutline = TreeOutline {
    grammar: &RUST_GRAMMAR,
    outline: crate::outline::rust_declarations,
    by_piece: true,
    nesting: Some(crate::outline::rust_nesting),
};
pub static RUST_MODE: MajorMode = MajorMode {
    name: Name::core("rust-mode"),
    label: "Rust",
    doc: Some("Rust source with its symbol outline"),
    grammar: Some(&RUST_GRAMMAR),
    icon: Some(Icon {
        glyph: "",
        face: MODELINE_ICON_RUST,

        listing: DIRECTORY_ENTRY_RUST,
    }),
    parent: Some(&PROG_MODE),
    capabilities: pere_core::capabilities![
        DefinitionRules => &crate::definition_rules::RUST,
        dyn Highlight => &TreeHighlight {
            syntax: "Rust",
            full_pass: true,
            typed_rows: true,
            colour: &RUST_COLOUR,
        },
        dyn Symbols => &RUST_OUTLINE,
        LocalsGrammar => &RUST_LOCALS,
        LanguageServer => &RUST_LANGUAGE_SERVER,
        TagsGrammar => &RUST_TAGS,
    ],
    ..MajorMode::BASE
};

pub static PYTHON_GRAMMAR: Grammar = Grammar::new("python", || tree_sitter_python::LANGUAGE.into());
pub static PYTHON_MODE: MajorMode = MajorMode {
    name: Name::core("python-mode"),
    label: "Python",
    doc: Some("Python source with its symbol outline"),
    grammar: Some(&PYTHON_GRAMMAR),
    icon: Some(Icon {
        glyph: "",
        face: MODELINE_ICON_PYTHON,

        listing: DIRECTORY_ENTRY_PYTHON,
    }),
    parent: Some(&PROG_MODE),
    capabilities: pere_core::capabilities![
        dyn Highlight => &TreeHighlight {
            syntax: "Python",
            full_pass: false,
            typed_rows: false,
            colour: &PYTHON_COLOUR,
        },
        DefinitionRules => &crate::definition_rules::PYTHON,
        dyn Symbols => &TreeOutline {
            grammar: &PYTHON_GRAMMAR,
            outline: crate::outline::declarations,
            by_piece: true,
            nesting: None,
        },
        LocalsGrammar => &PYTHON_LOCALS,
        TagsGrammar => &PYTHON_TAGS,
    ],
    ..MajorMode::BASE
};

pub static JS_GRAMMAR: Grammar =
    Grammar::new("javascript", || tree_sitter_javascript::LANGUAGE.into());
pub static JS_MODE: MajorMode = MajorMode {
    name: Name::core("js-mode"),
    label: "JavaScript",
    doc: Some("JavaScript source with its symbol outline"),
    grammar: Some(&JS_GRAMMAR),
    icon: Some(Icon {
        glyph: "",
        face: MODELINE_ICON_JAVASCRIPT,

        listing: DIRECTORY_ENTRY_JAVASCRIPT,
    }),
    symbol_chars: Some("$"),
    xref_family: Some(&JS_MODE),
    parent: Some(&PROG_MODE),
    capabilities: pere_core::capabilities![
        dyn Highlight => &SyntaxHighlight("js"),
        DefinitionRules => &crate::definition_rules::SCRIPT,
        dyn Symbols => &TreeOutline {
            grammar: &JS_GRAMMAR,
            outline: crate::outline::declarations,
            by_piece: true,
            nesting: None,
        },
        LocalsGrammar => &JS_LOCALS,
        TagsGrammar => &JS_TAGS,
    ],
    ..MajorMode::BASE
};

/// JavaScript modules, which differ from `js-mode` only in highlighting.
pub static JS_MODULE_MODE: MajorMode = MajorMode {
    name: Name::core("js-module-mode"),
    label: "JS Module",
    doc: Some("JavaScript module source (.mjs highlighting)"),
    parent: Some(&JS_MODE),
    capabilities: pere_core::capabilities![
        dyn Highlight => &ModuleHighlight,
    ],
    ..MajorMode::BASE
};

pub static TYPESCRIPT_GRAMMAR: Grammar = Grammar::new("typescript", || {
    tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()
});
pub static TYPESCRIPT_MODE: MajorMode = MajorMode {
    name: Name::core("typescript-mode"),
    label: "TypeScript",
    doc: Some("TypeScript source with its symbol outline"),
    grammar: Some(&TYPESCRIPT_GRAMMAR),
    icon: Some(Icon {
        glyph: "",
        face: MODELINE_ICON_TYPESCRIPT,

        listing: DIRECTORY_ENTRY_TYPESCRIPT,
    }),
    symbol_chars: Some("$"),
    xref_family: Some(&TYPESCRIPT_MODE),
    parent: Some(&PROG_MODE),
    capabilities: pere_core::capabilities![
        dyn Highlight => &SyntaxHighlight("TypeScript"),
        DefinitionRules => &crate::definition_rules::SCRIPT,
        dyn Symbols => &TreeOutline {
            grammar: &TYPESCRIPT_GRAMMAR,
            outline: crate::outline::declarations,
            by_piece: true,
            nesting: None,
        },
        LocalsGrammar => &TYPESCRIPT_LOCALS,
        TagsGrammar => &TYPESCRIPT_TAGS,
    ],
    ..MajorMode::BASE
};

pub static TSX_GRAMMAR: Grammar =
    Grammar::new("tsx", || tree_sitter_typescript::LANGUAGE_TSX.into());
pub static TSX_MODE: MajorMode = MajorMode {
    name: Name::core("tsx-mode"),
    label: "TSX",
    doc: Some("TypeScript JSX source with its symbol outline"),
    grammar: Some(&TSX_GRAMMAR),
    parent: Some(&TYPESCRIPT_MODE),
    capabilities: pere_core::capabilities![
        dyn Highlight => &SyntaxHighlight("tsx"),
        dyn Symbols => &TreeOutline {
            grammar: &TSX_GRAMMAR,
            outline: crate::outline::declarations,
            by_piece: true,
            nesting: None,
        },
        LocalsGrammar => &TSX_LOCALS,
        TagsGrammar => &TSX_TAGS,
    ],
    ..MajorMode::BASE
};

pub static GO_GRAMMAR: Grammar = Grammar::new("go", || tree_sitter_go::LANGUAGE.into());
pub static GO_MODE: MajorMode = MajorMode {
    icon: Some(Icon {
        glyph: "",
        face: MODELINE_ICON_GO,
        listing: DIRECTORY_ENTRY_GO,
    }),
    name: Name::core("go-mode"),
    label: "Go",
    doc: Some("Go source with its symbol outline"),
    grammar: Some(&GO_GRAMMAR),
    parent: Some(&PROG_MODE),
    capabilities: pere_core::capabilities![
        dyn Highlight => &TreeHighlight {
            syntax: "Go",
            full_pass: false,
            typed_rows: false,
            colour: &GO_COLOUR,
        },
        DefinitionRules => &crate::definition_rules::GO,
        dyn Symbols => &TreeOutline {
            grammar: &GO_GRAMMAR,
            outline: crate::outline::declarations,
            by_piece: true,
            nesting: None,
        },
        LocalsGrammar => &GO_LOCALS,
        TagsGrammar => &GO_TAGS,
    ],
    ..MajorMode::BASE
};

pub static C_TAGS: TagsGrammar = TagsGrammar::new(include_str!("tags/c.scm"));
pub static C_GRAMMAR: Grammar = Grammar::new("c", || tree_sitter_c::LANGUAGE.into());
pub static C_MODE: MajorMode = MajorMode {
    icon: Some(Icon {
        glyph: "",
        face: MODELINE_ICON_C,
        listing: DIRECTORY_ENTRY_C,
    }),
    name: Name::core("c-mode"),
    label: "C",
    doc: Some("C source with its symbol outline"),
    grammar: Some(&C_GRAMMAR),
    parent: Some(&PROG_MODE),
    capabilities: pere_core::capabilities![
        dyn Highlight => &SyntaxHighlight("C"),
        dyn Symbols => &TagsOutline::new(&C_GRAMMAR, &C_TAGS),
        TagsGrammar => &C_TAGS,
        DefinitionRules => &crate::definition_rules::C,
        LocalsGrammar => &C_LOCALS,
    ],
    ..MajorMode::BASE
};

pub static BASH_TAGS: TagsGrammar = TagsGrammar::new(include_str!("tags/bash.scm"));
pub static BASH_GRAMMAR: Grammar = Grammar::new("bash", || tree_sitter_bash::LANGUAGE.into());
pub static BASH_MODE: MajorMode = MajorMode {
    icon: Some(Icon {
        glyph: "",
        face: MODELINE_ICON_BASH,
        listing: DIRECTORY_ENTRY_BASH,
    }),
    name: Name::core("bash-mode"),
    label: "Bash",
    doc: Some("Bash source with its symbol outline"),
    grammar: Some(&BASH_GRAMMAR),
    parent: Some(&PROG_MODE),
    capabilities: pere_core::capabilities![
        dyn Highlight => &SyntaxHighlight("bash"),
        dyn Symbols => &TagsOutline::new(&BASH_GRAMMAR, &BASH_TAGS),
        TagsGrammar => &BASH_TAGS,
        DefinitionRules => &crate::definition_rules::BASH,
        LocalsGrammar => &BASH_LOCALS,
    ],
    ..MajorMode::BASE
};

#[cfg(feature = "lang-sql")]
pub static SQL_TAGS: TagsGrammar = TagsGrammar::with_name_delimiters(
    include_str!("tags/sql.scm"),
    &[("\"", "\""), ("`", "`"), ("[", "]")],
);
#[cfg(feature = "lang-sql")]
pub static SQL_GRAMMAR: Grammar = Grammar::new("sql", || tree_sitter_sequel::LANGUAGE.into());
#[cfg(feature = "lang-sql")]
pub static SQL_MODE: MajorMode = MajorMode {
    name: Name::core("sql-mode"),
    label: "SQL",
    doc: Some("SQL source with its symbol outline"),
    grammar: Some(&SQL_GRAMMAR),
    parent: Some(&PROG_MODE),
    capabilities: pere_core::capabilities![
        dyn Highlight => &SyntaxHighlight("SQL"),
        dyn Symbols => &TagsOutline::new(&SQL_GRAMMAR, &SQL_TAGS),
        TagsGrammar => &SQL_TAGS,
        DefinitionRules => &crate::definition_rules::SQL,
    ],
    ..MajorMode::BASE
};

#[cfg(feature = "lang-haskell")]
pub static HASKELL_TAGS: TagsGrammar = TagsGrammar::new(include_str!("tags/haskell.scm"));
#[cfg(feature = "lang-haskell")]
pub static HASKELL_GRAMMAR: Grammar =
    Grammar::new("haskell", || tree_sitter_haskell::LANGUAGE.into());
#[cfg(feature = "lang-haskell")]
pub static HASKELL_MODE: MajorMode = MajorMode {
    name: Name::core("haskell-mode"),
    label: "Haskell",
    doc: Some("Haskell source with its symbol outline"),
    grammar: Some(&HASKELL_GRAMMAR),
    symbol_chars: Some("'"),
    parent: Some(&PROG_MODE),
    capabilities: pere_core::capabilities![
        dyn Highlight => &SyntaxHighlight("Haskell"),
        dyn Symbols => &TagsOutline::new(&HASKELL_GRAMMAR, &HASKELL_TAGS),
        TagsGrammar => &HASKELL_TAGS,
        DefinitionRules => &crate::definition_rules::HASKELL,
    ],
    ..MajorMode::BASE
};

#[cfg(feature = "lang-lean")]
pub static LEAN_TAGS: TagsGrammar =
    TagsGrammar::with_name_delimiters(include_str!("tags/lean.scm"), &[("«", "»")]);
#[cfg(feature = "lang-lean")]
pub static LEAN_GRAMMAR: Grammar = Grammar::new("lean", || tree_sitter_lean4::LANGUAGE.into());
#[cfg(feature = "lang-lean")]
pub static LEAN_MODE: MajorMode = MajorMode {
    name: Name::core("lean-mode"),
    label: "Lean",
    doc: Some("Lean source with its symbol outline"),
    grammar: Some(&LEAN_GRAMMAR),
    symbol_chars: Some("'"),
    parent: Some(&PROG_MODE),
    capabilities: pere_core::capabilities![
        dyn Highlight => &SyntaxHighlight("Lean"),
        dyn Symbols => &TagsOutline::new(&LEAN_GRAMMAR, &LEAN_TAGS),
        TagsGrammar => &LEAN_TAGS,
        DefinitionRules => &crate::definition_rules::LEAN,
        LocalsGrammar => &LEAN_LOCALS,
    ],
    ..MajorMode::BASE
};

#[cfg(feature = "lang-nushell")]
pub static NUSHELL_TAGS: TagsGrammar = TagsGrammar::new(include_str!("tags/nushell.scm"));
#[cfg(feature = "lang-nushell")]
pub static NUSHELL_GRAMMAR: Grammar = Grammar::new("nu", || tree_sitter_nu::LANGUAGE.into());
#[cfg(feature = "lang-nushell")]
pub static NUSHELL_MODE: MajorMode = MajorMode {
    name: Name::core("nushell-mode"),
    label: "Nushell",
    // The shipped syntax pack has no Nushell grammar. Select plain explicitly
    // so both the viewer and Bat's CLI adapter ignore misleading filenames.
    doc: Some("Nushell source with its symbol outline"),
    grammar: Some(&NUSHELL_GRAMMAR),
    symbol_chars: Some("-"),
    parent: Some(&PROG_MODE),
    capabilities: pere_core::capabilities![
        dyn Highlight => &SyntaxHighlight("Plain Text"),
        dyn Symbols => &TagsOutline::new(&NUSHELL_GRAMMAR, &NUSHELL_TAGS),
        TagsGrammar => &NUSHELL_TAGS,
        DefinitionRules => &crate::definition_rules::NUSHELL,
        LocalsGrammar => &NUSHELL_LOCALS,
    ],
    ..MajorMode::BASE
};

#[cfg(feature = "lang-latex")]
pub static LATEX_TAGS: TagsGrammar =
    TagsGrammar::with_name_delimiters(include_str!("tags/latex.scm"), &[("{", "}")]);
#[cfg(feature = "lang-latex")]
pub static LATEX_GRAMMAR: Grammar = Grammar::new("latex", || tree_sitter_latex::LANGUAGE.into());
#[cfg(feature = "lang-latex")]
pub static LATEX_MODE: MajorMode = MajorMode {
    name: Name::core("latex-mode"),
    label: "LaTeX",
    doc: Some("LaTeX source with its symbol outline"),
    grammar: Some(&LATEX_GRAMMAR),
    symbol_chars: Some("\\:-"),
    parent: Some(&PROG_MODE),
    capabilities: pere_core::capabilities![
        dyn Highlight => &SyntaxHighlight("LaTeX"),
        dyn Symbols => &TagsOutline::new(&LATEX_GRAMMAR, &LATEX_TAGS),
        TagsGrammar => &LATEX_TAGS,
        DefinitionRules => &crate::definition_rules::LATEX,
    ],
    ..MajorMode::BASE
};

pub static JSON_GRAMMAR: Grammar = Grammar::new("json", || tree_sitter_json::LANGUAGE.into());
pub static JSON_MODE: MajorMode = MajorMode {
    name: Name::core("json-mode"),
    label: "JSON",
    doc: Some("JSON data with its key outline"),
    grammar: Some(&JSON_GRAMMAR),
    icon: Some(Icon {
        glyph: "",
        face: MODELINE_ICON_JSON,

        listing: DIRECTORY_ENTRY_JSON,
    }),
    parent: Some(&PROG_MODE),
    capabilities: pere_core::capabilities![
        dyn Highlight => &SyntaxHighlight("JSON"),
        dyn Symbols => &TreeOutline {
            grammar: &JSON_GRAMMAR,
            outline: crate::outline::json_outline,
            by_piece: false,
            nesting: None,
        },
    ],
    ..MajorMode::BASE
};

pub static TOML_GRAMMAR: Grammar = Grammar::new("toml", || tree_sitter_toml_ng::LANGUAGE.into());
pub static TOML_MODE: MajorMode = MajorMode {
    name: Name::core("toml-mode"),
    label: "TOML",
    doc: Some("TOML data with its table outline"),
    grammar: Some(&TOML_GRAMMAR),
    icon: Some(Icon {
        glyph: "",
        face: MODELINE_ICON_TOML,

        listing: DIRECTORY_ENTRY_TOML,
    }),
    parent: Some(&PROG_MODE),
    capabilities: pere_core::capabilities![
        dyn Highlight => &SyntaxHighlight("TOML"),
        dyn Symbols => &TreeOutline {
            grammar: &TOML_GRAMMAR,
            outline: crate::outline::toml_outline,
            by_piece: false,
            nesting: None,
        },
    ],
    ..MajorMode::BASE
};

pub static EMACS_LISP_GRAMMAR: Grammar =
    Grammar::new("elisp", || tree_sitter_elisp::LANGUAGE.into());
pub static EMACS_LISP_MODE: MajorMode = MajorMode {
    name: Name::core("emacs-lisp-mode"),
    label: "ELisp",
    doc: Some("Emacs Lisp source with its definition outline"),
    grammar: Some(&EMACS_LISP_GRAMMAR),
    icon: Some(Icon {
        glyph: "",
        face: MODELINE_ICON_ELISP,

        listing: DIRECTORY_ENTRY_ELISP,
    }),
    symbol_chars: Some("-+*/<>=!?$%&:^~"),
    parent: Some(&PROG_MODE),
    capabilities: pere_core::capabilities![
        DefinitionRules => &crate::definition_rules::EMACS_LISP,
        dyn Highlight => &ElispHighlight,
        dyn Symbols => &TreeOutline {
            grammar: &EMACS_LISP_GRAMMAR,
            outline: crate::outline::elisp_outline,
            by_piece: false,
            nesting: None,
        },
        LocalsGrammar => &ELISP_LOCALS,
        TagsGrammar => &ELISP_TAGS,
    ],
    ..MajorMode::BASE
};

/// Go module files (`go.mod`, `go.sum`, `go.work`) as raw text with the Go icon.
pub static GO_MODULE_MODE: MajorMode = MajorMode {
    name: Name::core("go-module-mode"),
    label: "Go module",
    doc: Some("Go module file as raw text"),
    parent: Some(&FUNDAMENTAL_MODE),
    weak_content_detection: true,
    icon: Some(Icon {
        glyph: "\u{e627}",
        face: MODELINE_ICON_GO,
        listing: DIRECTORY_ENTRY_GO,
    }),
    ..MajorMode::BASE
};

/// A Python dialect without a grammar of its own: highlighted by the bundled
/// Python syntax, with the Python icon.
macro_rules! python_dialects {
    ($( $id:ident, $name:literal, $label:literal; )*) => {
        $(pub static $id: MajorMode = MajorMode {
            name: Name::core($name),
            label: $label,
            doc: Some(concat!($label, " source, highlighted by its bundled syntax")),
            parent: Some(&PROG_MODE),
            icon: Some(Icon {
                glyph: "\u{e606}",
                face: MODELINE_ICON_PYTHON,
                listing: DIRECTORY_ENTRY_PYTHON,
            }),
            capabilities: pere_core::capabilities![
                dyn Highlight => &SyntaxHighlight("Python"),
            ],
            ..MajorMode::BASE
        };)*
    };
}

python_dialects! {
    CYTHON_MODE, "cython-mode", "Cython";
    SNAKEMAKE_MODE, "snakemake-mode", "Snakemake";
    XONSH_MODE, "xonsh-mode", "Xonsh";
}
