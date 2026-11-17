//! Each language's reference contexts and line syntax for `xref-dumb-jump`,
//! as [`DefinitionRules`] values.

use pere_syntax::definition_rules::{
    CharLiteral, DefinitionKind, DefinitionRules, LineSyntax, UseContext,
};

use DefinitionKind::*;

/// C-family comments and double-quoted strings.
const C_LIKE: LineSyntax = LineSyntax {
    line_comments: &["//"],
    block_comments: &[("/*", "*/")],
    quotes: &['"'],
    char_literal: Some(CharLiteral::Quoted('\'')),
};

pub static RUST: DefinitionRules = DefinitionRules::new(
    &[
        UseContext::new("", r"^!", &[Macro]),
        UseContext::new(r"\.\s*$", r"^\s*(?:::<[^>]*>\s*)?\(", &[Function]),
        UseContext::new(r"\.\s*$", "", &[Field]),
        UseContext::new("", r"^\s*::", &[Type, Module]),
        UseContext::new("", r"^\s*[({]", &[Function, Type, Variant]),
        UseContext::new(
            r"(?:->|\bdyn|\bimpl|<|\bas|\bwhere|(?:^|[^:]):)\s*$",
            "",
            &[Type],
        ),
    ],
    C_LIKE,
);

pub static PYTHON: DefinitionRules = DefinitionRules::new(
    &[
        UseContext::new(r"\.\s*$", r"^\s*\(", &[Function]),
        UseContext::new(r"\.\s*$", "", &[Field, Function]),
        UseContext::new("", r"^\s*\(", &[Function, Type]),
        UseContext::new(r"(?:->|\bexcept)\s*$", "", &[Type]),
    ],
    LineSyntax {
        line_comments: &["#"],
        block_comments: &[],
        quotes: &['"', '\''],
        char_literal: None,
    },
);

pub static GO: DefinitionRules = DefinitionRules::new(
    &[
        UseContext::new(r"\.\s*$", r"^\s*\(", &[Function]),
        UseContext::new(r"\.\s*$", "", &[Field, Type, Variable]),
        UseContext::new("", r"^\s*\(", &[Function, Type]),
    ],
    LineSyntax {
        line_comments: &["//"],
        block_comments: &[("/*", "*/")],
        quotes: &['"', '`'],
        char_literal: Some(CharLiteral::Quoted('\'')),
    },
);

/// JavaScript and TypeScript.
pub static SCRIPT: DefinitionRules = DefinitionRules::new(
    &[
        UseContext::new(r"\.\s*$", r"^\s*(?:<[^>]*>)?\(", &[Function]),
        UseContext::new(r"\.\s*$", "", &[Field, Function]),
        UseContext::new(r"\bnew\s+$", "", &[Type]),
        UseContext::new(
            r"(?:\bextends|\bimplements|\binstanceof|<|\bas|:)\s*$",
            "",
            &[Type],
        ),
        UseContext::new("", r"^\s*\(", &[Function]),
    ],
    LineSyntax {
        line_comments: &["//"],
        block_comments: &[("/*", "*/")],
        quotes: &['"', '\'', '`'],
        char_literal: None,
    },
);

pub static EMACS_LISP: DefinitionRules = DefinitionRules::new(
    &[
        UseContext::new(r"#'$", "", &[Function, Macro]),
        UseContext::new(r"\(\s*$", "", &[Function, Macro]),
        UseContext::new(r"'$", "", &[]),
        UseContext::new(r"(?:^|\s)$", "", &[Variable]),
    ],
    LineSyntax {
        line_comments: &[";"],
        block_comments: &[],
        quotes: &['"'],
        char_literal: Some(CharLiteral::Prefixed('?')),
    },
);

// These modes need lexical syntax for reference searches but no context-based
// kind narrowing yet.
pub static C: DefinitionRules = DefinitionRules::new(&[], C_LIKE);
pub static BASH: DefinitionRules = DefinitionRules::new(
    &[],
    LineSyntax {
        line_comments: &["#"],
        block_comments: &[],
        quotes: &['\'', '"', '`'],
        char_literal: None,
    },
);
#[cfg(feature = "lang-nushell")]
pub static NUSHELL: DefinitionRules = DefinitionRules::new(
    &[],
    LineSyntax {
        line_comments: &["#"],
        block_comments: &[],
        quotes: &['\'', '"', '`'],
        char_literal: None,
    },
);
#[cfg(feature = "lang-sql")]
pub static SQL: DefinitionRules = DefinitionRules::new(
    &[],
    LineSyntax {
        line_comments: &["--"],
        block_comments: &[("/*", "*/")],
        quotes: &['\''],
        char_literal: None,
    },
);
#[cfg(feature = "lang-haskell")]
pub static HASKELL: DefinitionRules = DefinitionRules::new(
    &[],
    LineSyntax {
        line_comments: &["--"],
        block_comments: &[("{-", "-}")],
        quotes: &['"'],
        char_literal: Some(CharLiteral::Quoted('\'')),
    },
);
#[cfg(feature = "lang-lean")]
pub static LEAN: DefinitionRules = DefinitionRules::new(
    &[],
    LineSyntax {
        line_comments: &["--"],
        block_comments: &[("/-", "-/")],
        quotes: &['"'],
        char_literal: None,
    },
);
#[cfg(feature = "lang-latex")]
pub static LATEX: DefinitionRules = DefinitionRules::new(
    &[],
    LineSyntax {
        line_comments: &["%"],
        block_comments: &[],
        quotes: &[],
        char_literal: None,
    },
);
