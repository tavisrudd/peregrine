//! Per-mode reference contexts and line syntax for `xref-dumb-jump`.
//!
//! Declaration recognition belongs to each mode's tags query. These tables
//! retain the text contexts used to narrow a reference and the lexical syntax
//! used by the shared search.

use regex::Regex;
use std::sync::OnceLock;

/// What a definition defines, as dumb-jump's rule types. A use's context
/// narrows the search to some kinds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DefinitionKind {
    Function,
    Theorem,
    Macro,
    Type,
    /// An enum variant.
    Variant,
    /// A struct, class or object field.
    Field,
    Variable,
    Module,
    Section,
    Label,
    Environment,
}

/// The text around a use that says what kind of definition it needs, as
/// dumb-jump's language contexts.
pub(crate) struct UseContext {
    /// Matches the line's text left of the name; empty matches anything.
    left: &'static str,
    /// Matches the text right of the name; empty matches anything.
    right: &'static str,
    kinds: &'static [DefinitionKind],
}

/// What makes text on one line a comment or a string.
pub(crate) struct LineSyntax {
    pub(crate) line_comments: &'static [&'static str],
    pub(crate) block_comments: &'static [(&'static str, &'static str)],
    /// Characters that open and close a string; a backslash escapes.
    pub(crate) quotes: &'static [char],
    /// How a character literal starts, so a quote inside one opens no
    /// string: `'\''` in Rust and Go, `?"` in Emacs Lisp.
    pub(crate) char_literal: Option<CharLiteral>,
}

/// The form of a character literal.
#[derive(Clone, Copy)]
pub(crate) enum CharLiteral {
    /// Between two of this quote: `'x'`, `'\''`.
    Quoted(char),
    /// After this prefix: `?x`, `?\"`.
    Prefixed(char),
}

/// `DefinitionRules` is the capability key of a mode's `xref-dumb-jump` rules
/// ([`pere_core::mode::MajorMode::get`]).
impl pere_core::capability::Capability for DefinitionRules {
    type Value = Self;
}

/// A language's reference contexts and line syntax.
pub(crate) struct DefinitionRules {
    contexts: &'static [UseContext],
    pub(crate) syntax: LineSyntax,
    compiled: OnceLock<Vec<(Regex, Regex)>>,
}

impl DefinitionRules {
    const fn new(contexts: &'static [UseContext], syntax: LineSyntax) -> Self {
        Self {
            contexts,
            syntax,
            compiled: OnceLock::new(),
        }
    }

    /// The kinds of definition a use needs, from the text `left` and
    /// `right` of its name: the first context that matches decides.
    pub(crate) fn context_kinds(
        &self,
        left: &str,
        right: &str,
    ) -> Option<&'static [DefinitionKind]> {
        let compiled = self.compiled.get_or_init(|| {
            self.contexts
                .iter()
                .map(|context| {
                    let compile = |pattern: &str| Regex::new(pattern).expect("context regex");
                    (compile(context.left), compile(context.right))
                })
                .collect()
        });
        self.contexts
            .iter()
            .zip(compiled)
            .find(|(_, (l, r))| l.is_match(left) && r.is_match(right))
            .map(|(context, _)| context.kinds)
    }
}

use DefinitionKind::*;

const fn context(
    left: &'static str,
    right: &'static str,
    kinds: &'static [DefinitionKind],
) -> UseContext {
    UseContext { left, right, kinds }
}

/// C-family comments and double-quoted strings.
const C_LIKE: LineSyntax = LineSyntax {
    line_comments: &["//"],
    block_comments: &[("/*", "*/")],
    quotes: &['"'],
    char_literal: Some(CharLiteral::Quoted('\'')),
};

pub(crate) static RUST: DefinitionRules = DefinitionRules::new(
    &[
        context("", r"^!", &[Macro]),
        context(r"\.\s*$", r"^\s*(?:::<[^>]*>\s*)?\(", &[Function]),
        context(r"\.\s*$", "", &[Field]),
        context("", r"^\s*::", &[Type, Module]),
        context("", r"^\s*[({]", &[Function, Type, Variant]),
        context(
            r"(?:->|\bdyn|\bimpl|<|\bas|\bwhere|(?:^|[^:]):)\s*$",
            "",
            &[Type],
        ),
    ],
    C_LIKE,
);

pub(crate) static PYTHON: DefinitionRules = DefinitionRules::new(
    &[
        context(r"\.\s*$", r"^\s*\(", &[Function]),
        context(r"\.\s*$", "", &[Field, Function]),
        context("", r"^\s*\(", &[Function, Type]),
        context(r"(?:->|\bexcept)\s*$", "", &[Type]),
    ],
    LineSyntax {
        line_comments: &["#"],
        block_comments: &[],
        quotes: &['"', '\''],
        char_literal: None,
    },
);

pub(crate) static GO: DefinitionRules = DefinitionRules::new(
    &[
        context(r"\.\s*$", r"^\s*\(", &[Function]),
        context(r"\.\s*$", "", &[Field, Type, Variable]),
        context("", r"^\s*\(", &[Function, Type]),
    ],
    LineSyntax {
        line_comments: &["//"],
        block_comments: &[("/*", "*/")],
        quotes: &['"', '`'],
        char_literal: Some(CharLiteral::Quoted('\'')),
    },
);

/// JavaScript and TypeScript.
pub(crate) static SCRIPT: DefinitionRules = DefinitionRules::new(
    &[
        context(r"\.\s*$", r"^\s*(?:<[^>]*>)?\(", &[Function]),
        context(r"\.\s*$", "", &[Field, Function]),
        context(r"\bnew\s+$", "", &[Type]),
        context(
            r"(?:\bextends|\bimplements|\binstanceof|<|\bas|:)\s*$",
            "",
            &[Type],
        ),
        context("", r"^\s*\(", &[Function]),
    ],
    LineSyntax {
        line_comments: &["//"],
        block_comments: &[("/*", "*/")],
        quotes: &['"', '\'', '`'],
        char_literal: None,
    },
);

pub(crate) static EMACS_LISP: DefinitionRules = DefinitionRules::new(
    &[
        context(r"#'$", "", &[Function, Macro]),
        context(r"\(\s*$", "", &[Function, Macro]),
        context(r"'$", "", &[]),
        context(r"(?:^|\s)$", "", &[Variable]),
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
pub(crate) static C: DefinitionRules = DefinitionRules::new(&[], C_LIKE);
pub(crate) static BASH: DefinitionRules = DefinitionRules::new(
    &[],
    LineSyntax {
        line_comments: &["#"],
        block_comments: &[],
        quotes: &['\'', '"', '`'],
        char_literal: None,
    },
);
pub(crate) static NUSHELL: DefinitionRules = DefinitionRules::new(
    &[],
    LineSyntax {
        line_comments: &["#"],
        block_comments: &[],
        quotes: &['\'', '"', '`'],
        char_literal: None,
    },
);
pub(crate) static SQL: DefinitionRules = DefinitionRules::new(
    &[],
    LineSyntax {
        line_comments: &["--"],
        block_comments: &[("/*", "*/")],
        quotes: &['\''],
        char_literal: None,
    },
);
pub(crate) static HASKELL: DefinitionRules = DefinitionRules::new(
    &[],
    LineSyntax {
        line_comments: &["--"],
        block_comments: &[("{-", "-}")],
        quotes: &['"'],
        char_literal: Some(CharLiteral::Quoted('\'')),
    },
);
pub(crate) static LEAN: DefinitionRules = DefinitionRules::new(
    &[],
    LineSyntax {
        line_comments: &["--"],
        block_comments: &[("/-", "-/")],
        quotes: &['"'],
        char_literal: None,
    },
);
pub(crate) static LATEX: DefinitionRules = DefinitionRules::new(
    &[],
    LineSyntax {
        line_comments: &["%"],
        block_comments: &[],
        quotes: &[],
        char_literal: None,
    },
);
