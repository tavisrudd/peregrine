//! What a mode tells `xref-dumb-jump` about its language: the text contexts
//! that narrow a reference and the lexical syntax of one line. Declaration
//! recognition belongs to each mode's tags query.

use regex::Regex;
use std::sync::OnceLock;

/// What a definition defines, as dumb-jump's rule types. A use's context
/// narrows the search to some kinds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DefinitionKind {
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
pub struct UseContext {
    /// Matches the line's text left of the name; empty matches anything.
    left: &'static str,
    /// Matches the text right of the name; empty matches anything.
    right: &'static str,
    kinds: &'static [DefinitionKind],
}

/// What makes text on one line a comment or a string.
pub struct LineSyntax {
    pub line_comments: &'static [&'static str],
    pub block_comments: &'static [(&'static str, &'static str)],
    /// Characters that open and close a string; a backslash escapes.
    pub quotes: &'static [char],
    /// How a character literal starts, so a quote inside one opens no
    /// string: `'\''` in Rust and Go, `?"` in Emacs Lisp.
    pub char_literal: Option<CharLiteral>,
}

/// The form of a character literal.
#[derive(Clone, Copy)]
pub enum CharLiteral {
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
pub struct DefinitionRules {
    contexts: &'static [UseContext],
    pub syntax: LineSyntax,
    compiled: OnceLock<Vec<(Regex, Regex)>>,
}

impl DefinitionRules {
    pub const fn new(contexts: &'static [UseContext], syntax: LineSyntax) -> Self {
        Self {
            contexts,
            syntax,
            compiled: OnceLock::new(),
        }
    }

    /// The kinds of definition a use needs, from the text `left` and
    /// `right` of its name: the first context that matches decides.
    pub fn context_kinds(&self, left: &str, right: &str) -> Option<&'static [DefinitionKind]> {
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

impl UseContext {
    /// The kinds a use needs when the text `left` and `right` of its name
    /// match these patterns (empty matches anything).
    pub const fn new(
        left: &'static str,
        right: &'static str,
        kinds: &'static [DefinitionKind],
    ) -> Self {
        Self { left, right, kinds }
    }
}
