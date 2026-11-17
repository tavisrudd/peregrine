//! The Singular syntax: a small syntect definition for `.sing` files, kept in a
//! set of its own beside bat's bundled syntaxes (bat has none for Singular).
//! It is built from syntect's public definition types, so it needs no YAML
//! loader dependency.

use std::collections::HashMap;
use syntect::parsing::{
    Scope, SyntaxDefinition, SyntaxReference, SyntaxSet, SyntaxSetBuilder,
    syntax_definition::{Context, ContextReference, MatchOperation, MatchPattern, Pattern},
};

/// The name and file extension the Singular syntax answers to.
const SINGULAR_TOKEN: &str = "Singular";

/// Control flow, as C's `keyword.control`.
const CONTROL: &str = "if|else|while|for|break|continue|return";
/// Commands and declarations that C lacks.
const KEYWORDS: &str = "proc|LIB|load|export|exportto|importfrom|execute|kill|keepring|setring|\
     quit|exit|system|print|write|read|help|example|listvar|option|attrib|typeof|defined|\
     parameter|basering";
/// Singular's type names.
const TYPES: &str = "ring|qring|ideal|poly|vector|module|matrix|number|int|bigint|intvec|\
     intmat|bigintmat|string|list|map|resolution|link|def|package|coeffs";

fn scope(name: &str) -> Scope {
    Scope::new(name).expect("valid scope name")
}

fn rule(regex: String, scopes: &[&str], operation: MatchOperation) -> Pattern {
    Pattern::Match(MatchPattern::new(
        false,
        regex,
        scopes.iter().map(|name| scope(name)).collect(),
        None,
        operation,
        None,
    ))
}

/// Push the context `name` of this syntax. syntect marks its context
/// references non-exhaustive, so outside code builds one through its serde
/// form (a named reference is `{"Named": "..."}`).
fn push(name: &str) -> MatchOperation {
    let reference =
        serde_json::from_value::<ContextReference>(serde_json::json!({ "Named": name }))
            .expect("named context reference");
    MatchOperation::Push(vec![reference])
}

fn context(meta_scope: &[&str], patterns: Vec<Pattern>) -> Context {
    let mut context = Context::new(false);
    context.meta_scope = meta_scope.iter().map(|name| scope(name)).collect();
    context.patterns = patterns;
    context
}

fn singular_definition() -> SyntaxDefinition {
    // A polynomial term is one token: a coefficient with variables and
    // exponents (`3x2y`), or an indexed variable (`x(1)`, `t(1,2)`).
    let indexed = r"\b[A-Za-z]\w{0,2}\(\s*\d+(?:\s*,\s*\d+)*\s*\)";
    let term = r"\b\d+(?:\.\d+)?[A-Za-z_]\w*(?:\(\s*\d+(?:\s*,\s*\d+)*\s*\))?";
    let main = vec![
        rule(
            r"//.*$".into(),
            &["comment.line.double-slash.singular"],
            MatchOperation::None,
        ),
        rule(
            r"/\*".into(),
            &[
                "comment.block.singular",
                "punctuation.definition.comment.singular",
            ],
            push("block-comment"),
        ),
        rule(
            r#"""#.into(),
            &[
                "string.quoted.double.singular",
                "punctuation.definition.string.begin.singular",
            ],
            push("string"),
        ),
        Pattern::Match(MatchPattern::new(
            true,
            r"\b(proc)(\s+)([A-Za-z_]\w*)".into(),
            Vec::new(),
            Some(vec![
                (1, vec![scope("storage.type.function.singular")]),
                (3, vec![scope("entity.name.function.singular")]),
            ]),
            MatchOperation::None,
            None,
        )),
        rule(
            format!(r"\b(?:{CONTROL})\b"),
            &["keyword.control.singular"],
            MatchOperation::None,
        ),
        rule(
            format!(r"\b(?:{TYPES})\b"),
            &["storage.type.singular"],
            MatchOperation::None,
        ),
        rule(
            format!(r"\b(?:{KEYWORDS})\b"),
            &["keyword.other.singular"],
            MatchOperation::None,
        ),
        rule(
            term.into(),
            &["constant.numeric.polynomial.singular"],
            MatchOperation::None,
        ),
        rule(
            indexed.into(),
            &["variable.other.indexed.singular"],
            MatchOperation::None,
        ),
        rule(
            r"\b\d+(?:\.\d+)?\b".into(),
            &["constant.numeric.singular"],
            MatchOperation::None,
        ),
        rule(
            r"\b[A-Za-z_]\w*\b".into(),
            &["variable.other.singular"],
            MatchOperation::None,
        ),
    ];
    let block_comment = vec![rule(
        r"\*/".into(),
        &["punctuation.definition.comment.singular"],
        MatchOperation::Pop,
    )];
    let string = vec![
        rule(
            r"\\.".into(),
            &["constant.character.escape.singular"],
            MatchOperation::None,
        ),
        rule(
            r#"""#.into(),
            &["punctuation.definition.string.end.singular"],
            MatchOperation::Pop,
        ),
    ];
    let mut contexts = HashMap::new();
    // syntect starts parsing in `__start`, which the YAML loader normally
    // adds: it carries the file scope and enters `main` at once.
    let mut start = context(&[], vec![rule(String::new(), &[], push("main"))]);
    start.meta_content_scope = vec![scope("source.singular")];
    contexts.insert("__start".to_owned(), start);
    contexts.insert("main".to_owned(), context(&[], main));
    contexts.insert(
        "block-comment".to_owned(),
        context(&["comment.block.singular"], block_comment),
    );
    contexts.insert(
        "string".to_owned(),
        context(&["string.quoted.double.singular"], string),
    );
    SyntaxDefinition {
        name: SINGULAR_TOKEN.to_owned(),
        file_extensions: vec!["sing".to_owned()],
        scope: scope("source.singular"),
        first_line_match: None,
        hidden: false,
        variables: HashMap::new(),
        contexts,
    }
}

/// A syntax set holding only Singular (plus the empty plain-text syntax every
/// set must carry), applied when bat's set has no syntax for the token.
pub(crate) fn singular_syntax_set() -> SyntaxSet {
    let mut builder = SyntaxSetBuilder::new();
    builder.add(SyntaxDefinition {
        name: "Plain Text".to_owned(),
        file_extensions: vec!["txt".to_owned()],
        scope: scope("text.plain"),
        first_line_match: None,
        hidden: false,
        variables: HashMap::new(),
        contexts: HashMap::from([("main".to_owned(), context(&[], Vec::new()))]),
    });
    builder.add(singular_definition());
    builder.build()
}

/// The lazily built set of syntaxes bat lacks, shared by the source view and
/// the document code blocks.
fn extra_syntax_set() -> &'static SyntaxSet {
    static EXTRA: std::sync::OnceLock<SyntaxSet> = std::sync::OnceLock::new();
    EXTRA.get_or_init(singular_syntax_set)
}

/// The extra syntax for `token` with the set that owns it, for a caller whose
/// own set had no syntax for the token. The set is built on the first call.
pub(crate) fn find_extra_syntax(
    token: &str,
) -> Option<(&'static SyntaxSet, &'static SyntaxReference)> {
    let extra = extra_syntax_set();
    extra
        .find_syntax_by_token(token)
        .filter(|found| !std::ptr::eq(*found, extra.find_syntax_plain_text()))
        .map(|found| (extra, found))
}

#[cfg(test)]
mod tests;
