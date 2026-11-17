//! The base package's mode descriptors: the icon-only modes, the languages
//! a bundled bat syntax highlights (diff among them), and the YAML and
//! configuration modes.

use crate::base_faces::*;
use pere_core::command_name::Name;
use pere_core::mode::{Icon, MajorMode};
use pere_syntax::highlight::{Highlight, SyntaxHighlight};
use pere_syntax::prog::prog_faces::*;
use pere_syntax::prog::{CommonCommentLinks, FUNDAMENTAL_MODE, PROG_MODE, TEXT_MODE};

// Icon-only modes share the same raw-text behavior and content-detection policy.
macro_rules! raw_icon_modes {
    ($( $id:ident, $name:literal, $label:literal, $doc:literal, $glyph:literal, $face:ident, $listing:ident; )*) => {
        $(pub static $id: MajorMode = MajorMode {
            name: Name::core($name),
            label: $label,
            doc: Some($doc),
            parent: Some(&FUNDAMENTAL_MODE),
            weak_content_detection: true,
            icon: Some(Icon { glyph: $glyph, face: $face, listing: $listing }),
            ..MajorMode::BASE
        };)*
    };
}

raw_icon_modes! {
    NIX_MODE, "nix-mode", "Nix", "Nix file as raw text", "", MODELINE_ICON_NIX, DIRECTORY_ENTRY_NIX;
    MAKEFILE_MODE, "makefile-mode", "Makefile", "Makefile file as raw text", "", MODELINE_ICON_MAKEFILE, DIRECTORY_ENTRY_MAKEFILE;
    LOCK_MODE, "lock-mode", "Lock", "Lock file as raw text", "", MODELINE_ICON_LOCK, DIRECTORY_ENTRY_LOCK;
    LICENSE_MODE, "license-mode", "License", "License file as raw text", "", MODELINE_ICON_LICENSE, DIRECTORY_ENTRY_LICENSE;
    IMAGE_MODE, "image-mode", "Image", "Image file as raw text", "", MODELINE_ICON_IMAGE, DIRECTORY_ENTRY_IMAGE;
    ARCHIVE_MODE, "archive-mode", "Archive", "Archive file as raw text", "", MODELINE_ICON_ARCHIVE, DIRECTORY_ENTRY_ARCHIVE;
    PDF_MODE, "pdf-mode", "PDF", "PDF file as raw text", "", MODELINE_ICON_PDF, DIRECTORY_ENTRY_PDF;
    DOCKERFILE_MODE, "dockerfile-mode", "Dockerfile", "Dockerfile file as raw text", "󰡨", MODELINE_ICON_DOCKERFILE, DIRECTORY_ENTRY_DOCKERFILE;
    CSS_MODE, "css-mode", "CSS", "CSS file as raw text", "", MODELINE_ICON_CSS, DIRECTORY_ENTRY_CSS;
    HTML_MODE, "html-mode", "HTML", "HTML file as raw text", "", MODELINE_ICON_HTML, DIRECTORY_ENTRY_HTML;
    CPP_MODE, "cpp-mode", "C++", "C++ file as raw text", "", MODELINE_ICON_CPP, DIRECTORY_ENTRY_CPP;
}

// Modes highlighted by a bundled bat syntax, with no outline grammar. The
// explicit syntax highlights a file found by its content as well as by name.
macro_rules! syntax_modes {
    ($( $id:ident, $name:literal, $label:literal, $syntax:literal, $parent:ident, $glyph:literal, $face:ident, $listing:ident; )*) => {
        $(pub static $id: MajorMode = MajorMode {
            name: Name::core($name),
            label: $label,
            doc: Some(concat!($label, " source, highlighted by its bundled syntax")),
            parent: Some(&$parent),
            icon: Some(Icon { glyph: $glyph, face: $face, listing: $listing }),
            capabilities: pere_core::capabilities![
                dyn Highlight => &SyntaxHighlight($syntax),
            ],
            ..MajorMode::BASE
        };)*
    };
}

syntax_modes! {
    XML_MODE, "xml-mode", "XML", "XML", TEXT_MODE, "󰗀", MODELINE_ICON_XML, DIRECTORY_ENTRY_XML;
    PERL_MODE, "perl-mode", "Perl", "Perl", PROG_MODE, "", MODELINE_ICON_PERL, DIRECTORY_ENTRY_PERL;
    RUBY_MODE, "ruby-mode", "Ruby", "Ruby", PROG_MODE, "", MODELINE_ICON_RUBY, DIRECTORY_ENTRY_RUBY;
    LUA_MODE, "lua-mode", "Lua", "Lua", PROG_MODE, "", MODELINE_ICON_LUA, DIRECTORY_ENTRY_LUA;
    PHP_MODE, "php-mode", "PHP", "PHP", PROG_MODE, "", MODELINE_ICON_PHP, DIRECTORY_ENTRY_PHP;
    JAVA_MODE, "java-mode", "Java", "Java", PROG_MODE, "", MODELINE_ICON_JAVA, DIRECTORY_ENTRY_JAVA;
    CSHARP_MODE, "csharp-mode", "C#", "C#", PROG_MODE, "󰌛", MODELINE_ICON_CSHARP, DIRECTORY_ENTRY_CSHARP;
    ELIXIR_MODE, "elixir-mode", "Elixir", "Elixir", PROG_MODE, "", MODELINE_ICON_ELIXIR, DIRECTORY_ENTRY_ELIXIR;
    HEEX_MODE, "heex-mode", "HEEx", "HTML (EEx)", PROG_MODE, "", MODELINE_ICON_ELIXIR, DIRECTORY_ENTRY_ELIXIR;
    TCL_MODE, "tcl-mode", "Tcl", "Tcl", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    SINGULAR_MODE, "singular-mode", "Singular", "Singular", PROG_MODE, "󰿈", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    AWK_MODE, "awk-mode", "AWK", "AWK", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    SCHEME_MODE, "scheme-mode", "Scheme", "Lisp", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    LISP_MODE, "lisp-mode", "Lisp", "Lisp", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    CMAKE_MODE, "cmake-mode", "CMake", "CMake", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    FORTRAN_MODE, "fortran-mode", "Fortran", "Fortran (Fixed Form)", PROG_MODE, "󱈚", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    F90_MODE, "f90-mode", "F90", "Fortran (Modern)", PROG_MODE, "󱈚", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    PASCAL_MODE, "pascal-mode", "Pascal", "Pascal", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    ASM_MODE, "asm-mode", "Assembly", "x86_64 Assembly", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    DIFF_MODE, "diff-mode", "Diff", "Diff", FUNDAMENTAL_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    RST_MODE, "rst-mode", "reST", "reStructuredText", TEXT_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    BAT_MODE, "bat-mode", "Batch", "Batch File", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    BIBTEX_MODE, "bibtex-mode", "BibTeX", "BibTeX", TEXT_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    NROFF_MODE, "nroff-mode", "Nroff", "Groff/troff", TEXT_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    VHDL_MODE, "vhdl-mode", "VHDL", "VHDL", PROG_MODE, "󰘚", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    VERILOG_MODE, "verilog-mode", "Verilog", "Verilog", PROG_MODE, "󰘚", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    ZIG_MODE, "zig-mode", "Zig", "Zig", PROG_MODE, "", MODELINE_ICON_ZIG, DIRECTORY_ENTRY_ZIG;
    KOTLIN_MODE, "kotlin-mode", "Kotlin", "Kotlin", PROG_MODE, "", MODELINE_ICON_KOTLIN, DIRECTORY_ENTRY_KOTLIN;
    SWIFT_MODE, "swift-mode", "Swift", "Swift", PROG_MODE, "", MODELINE_ICON_SWIFT, DIRECTORY_ENTRY_SWIFT;
    SCALA_MODE, "scala-mode", "Scala", "Scala", PROG_MODE, "", MODELINE_ICON_SCALA, DIRECTORY_ENTRY_SCALA;
    DART_MODE, "dart-mode", "Dart", "Dart", PROG_MODE, "", MODELINE_ICON_DART, DIRECTORY_ENTRY_DART;
    JULIA_MODE, "julia-mode", "Julia", "Julia", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    OCAML_MODE, "ocaml-mode", "OCaml", "OCaml", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    FSHARP_MODE, "fsharp-mode", "F#", "F#", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    ERLANG_MODE, "erlang-mode", "Erlang", "Erlang", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    CLOJURE_MODE, "clojure-mode", "Clojure", "Clojure", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    ELM_MODE, "elm-mode", "Elm", "Elm", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    NIM_MODE, "nim-mode", "Nim", "Nim", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    CRYSTAL_MODE, "crystal-mode", "Crystal", "Crystal", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    R_MODE, "r-mode", "R", "R", PROG_MODE, "󰟔", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    GROOVY_MODE, "groovy-mode", "Groovy", "Groovy", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    TERRAFORM_MODE, "terraform-mode", "Terraform", "Terraform", PROG_MODE, "󱁢", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    PROTOBUF_MODE, "protobuf-mode", "Protobuf", "Protocol Buffer", PROG_MODE, "󰿘", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    GRAPHQL_MODE, "graphql-mode", "GraphQL", "GraphQL", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    SOLIDITY_MODE, "solidity-mode", "Solidity", "Solidity", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    SVELTE_MODE, "svelte-mode", "Svelte", "Svelte", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    VUE_MODE, "vue-mode", "Vue", "Vue Component", PROG_MODE, "󰡄", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    POWERSHELL_MODE, "powershell-mode", "PowerShell", "PowerShell", PROG_MODE, "󰨊", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    FISH_MODE, "fish-mode", "Fish", "Fish", PROG_MODE, "󰈺", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    TYPST_MODE, "typst-mode", "Typst", "Typst", TEXT_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    SASS_MODE, "sass-mode", "Sass", "Sass", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    COFFEE_MODE, "coffee-mode", "CoffeeScript", "CoffeeScript", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    D_MODE, "d-mode", "D", "D", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    PUPPET_MODE, "puppet-mode", "Puppet", "Puppet", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    RACKET_MODE, "racket-mode", "Racket", "Racket", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    GLSL_MODE, "glsl-mode", "GLSL", "GLSL", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    WGSL_MODE, "wgsl-mode", "WGSL", "WGSL", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    JSONNET_MODE, "jsonnet-mode", "Jsonnet", "jsonnet", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    STARLARK_MODE, "starlark-mode", "Starlark", "Python", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    ODIN_MODE, "odin-mode", "Odin", "Odin", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
}

pub static YAML_MODE: MajorMode = MajorMode {
    name: Name::core("yaml-mode"),
    label: "YAML",
    doc: Some("YAML source with embedded literal-block highlighting"),
    parent: Some(&FUNDAMENTAL_MODE),
    comment_links: Some(&CommonCommentLinks),
    capabilities: pere_core::capabilities![
        dyn Highlight => &crate::yaml::YamlHighlight,
    ],
    ..MajorMode::BASE
};

pub static CONF_MODE: MajorMode = MajorMode {
    name: Name::core("conf-mode"),
    label: "Config",
    doc: Some("Configuration text with format-specific or generic highlighting"),
    weak_content_detection: true,
    parent: Some(&FUNDAMENTAL_MODE),
    comment_links: Some(&CommonCommentLinks),
    capabilities: pere_core::capabilities![
        dyn Highlight => &ConfigHighlight,
    ],
    ..MajorMode::BASE
};

struct ConfigHighlight;

impl Highlight for ConfigHighlight {
    fn fallback_syntax(&self) -> Option<&'static str> {
        Some("DotENV")
    }
}
