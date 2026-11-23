//! Parsed lexical predicates shared by candidate matching and content backends.

use std::mem::take;
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct QueryOptions {
    pub word_prefixes: bool,
    pub fuzzy: bool,
}

impl QueryOptions {
    pub const PATH: Self = Self {
        word_prefixes: true,
        fuzzy: false,
    };
}

/// Matching-unit policy belongs to the search consumer, not lexical operators.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum MatchScope {
    #[default]
    Line,
    File,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Term {
    Bare(String),
    Literal(String),
    Boundary(String),
    Prefix(String),
    Suffix(String),
    FullLine(String),
    Fuzzy(String),
    Initialism(String),
    Regex { pattern: String, flags: String },
    Not(Box<Term>),
    Annotation(Box<Term>),
    Ignore,
    Ordered(Vec<Vec<Term>>),
    Invalid(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Query {
    /// AND of groups, each containing OR alternatives.
    pub groups: Vec<Vec<Term>>,
}

/// Directory filtering extends the lexical grammar with a file/content separator.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DirectoryQuery {
    pub files: Query,
    /// Original lexical file syntax; callers may retain it without reconstructing ASTs.
    pub file_source: String,
    pub content: ContentQuery,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ContentQuery {
    Absent,
    Pending,
    Active(Query),
}

impl DirectoryQuery {
    /// The first unescaped # or ; outside a closed explicit regex or bare
    /// character class separates content; ; is the unshifted spelling of #.
    /// Forced literal terms still escape a literal separator as \# or \;.
    /// Later separator characters belong to the content's ordinary lexical syntax.
    pub fn parse(source: &str) -> Self {
        let split = content_separator(source);
        let file_source = split.map_or(source, |at| &source[..at]).to_owned();
        let files = Query::parse(&file_source);
        let content = match split {
            None => ContentQuery::Absent,
            Some(at) if source[at + 1..].trim().is_empty() => ContentQuery::Pending,
            Some(at) => ContentQuery::Active(Query::parse(&source[at + 1..])),
        };
        Self {
            files,
            file_source,
            content,
        }
    }
}

/// Either character splits a directory query into its file and content halves.
const CONTENT_SEPARATORS: [char; 2] = ['#', ';'];

fn content_separator(source: &str) -> Option<usize> {
    for (start, end) in token_spans(source) {
        let token = &source[start..end];
        let bare = matches!(parse_term(token.to_owned()), Term::Bare(_));
        let wrappers = token.chars().take_while(|c| matches!(c, '!' | '&')).count();
        let regex_end = regex_end(&token[wrappers..]).map(|end| wrappers + end);
        let mut protected_until = regex_end.unwrap_or(0);
        let mut escaped = false;
        for (at, scalar) in token.char_indices() {
            if at < protected_until {
                continue;
            }
            if escaped {
                escaped = false;
                continue;
            }
            if scalar == '\\' {
                escaped = true;
                continue;
            }
            if scalar == '['
                && bare
                && let Some(end) = class_end(&token[at + 1..])
            {
                protected_until = at + 1 + end;
                continue;
            }
            if CONTENT_SEPARATORS.contains(&scalar) {
                return Some(start + at);
            }
        }
    }
    None
}

impl Query {
    /// Prove that every candidate matched by this query also matches `old`.
    /// Unknown predicate relationships deliberately fall back to a full scan.
    pub fn refines(&self, old: &Self, options: QueryOptions, old_options: QueryOptions) -> bool {
        options == old_options
            && self.groups.iter().flatten().all(provable_term)
            && old.groups.iter().flatten().all(provable_term)
            && old.groups.iter().all(|old_group| {
                self.groups.iter().any(|new_group| {
                    new_group.iter().all(|new_term| {
                        old_group
                            .iter()
                            .any(|old_term| term_implies(new_term, old_term))
                    })
                })
            })
    }

    pub fn parse(query: &str) -> Self {
        let tokens = token_spans(query);
        let mut groups: Vec<Vec<Term>> = Vec::new();
        let mut links = query.contains('>').then(Vec::new);
        let mut alternative = false;
        let mut ordered = false;
        for (start, end) in tokens {
            let token = &query[start..end];
            let operator = token == ">"
                && start > 0
                && end < query.len()
                && query[..start]
                    .chars()
                    .next_back()
                    .is_some_and(char::is_whitespace)
                && query[end..].chars().next().is_some_and(char::is_whitespace);
            if token == "|" {
                alternative = true;
            } else if operator {
                if groups.is_empty() || ordered || alternative {
                    groups.push(vec![Term::Invalid(
                        "Ordered operator needs a positive operand".into(),
                    )]);
                    if let Some(links) = &mut links {
                        links.push(false);
                    }
                } else {
                    ordered = true;
                }
            } else {
                let term = parse_term(token.to_owned());
                if alternative && !groups.is_empty() && !ordered {
                    groups.last_mut().unwrap().push(term);
                } else {
                    groups.push(vec![term]);
                    if let Some(links) = &mut links {
                        links.push(ordered);
                    }
                }
                alternative = false;
                ordered = false;
            }
        }
        let Some(links) = links else {
            return Self { groups };
        };
        let mut output = Vec::new();
        let mut chain: Vec<Vec<Term>> = Vec::new();
        for (group, linked) in groups.into_iter().zip(links) {
            if linked {
                if chain.is_empty() {
                    chain.push(output.pop().unwrap());
                }
                chain.push(group);
            } else {
                if !chain.is_empty() {
                    output.push(vec![Term::Ordered(take(&mut chain))]);
                }
                output.push(group);
            }
        }
        if !chain.is_empty() {
            output.push(vec![Term::Ordered(chain)]);
        }
        Self { groups: output }
    }
}

fn provable_term(term: &Term) -> bool {
    match term {
        Term::Invalid(_) | Term::Regex { .. } | Term::Ordered(_) => false,
        Term::Not(inner) | Term::Annotation(inner) => provable_term(inner),
        _ => true,
    }
}

fn term_implies(new: &Term, old: &Term) -> bool {
    if new == old || matches!(old, Term::Ignore) {
        return true;
    }
    match (new, old) {
        (Term::Annotation(new), Term::Annotation(old)) => term_implies(new, old),
        (Term::Literal(new), Term::Literal(old))
        | (Term::Fuzzy(new), Term::Fuzzy(old))
        | (Term::Initialism(new), Term::Initialism(old)) => new.starts_with(old),
        (Term::Bare(new), Term::Bare(old)) => {
            new.starts_with(old)
                && new.chars().all(char::is_alphanumeric)
                && old.chars().all(char::is_alphanumeric)
        }
        _ => false,
    }
}

/// The one lexical scanner: byte spans preserve escaped characters and raw
/// regex bodies. Query parsing and directory separator recognition both use it.
fn token_spans(query: &str) -> Vec<(usize, usize)> {
    let mut tokens = Vec::new();
    let mut start = None;
    let mut regex = false;
    let mut escaped = false;
    for (at, scalar) in query.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if scalar == '\\' {
            escaped = true;
            start.get_or_insert(at);
            continue;
        }
        if scalar == '/' {
            if regex {
                regex = false;
            } else if query[start.unwrap_or(at)..at]
                .chars()
                .all(|c| matches!(c, '!' | '&'))
                && regex_end(&query[at..]).is_some()
            {
                regex = true;
            }
        }
        if !regex && (scalar.is_whitespace() || scalar == '|') {
            if let Some(begin) = start.take() {
                tokens.push((begin, at));
            }
            if scalar == '|' {
                tokens.push((at, at + 1));
            }
        } else {
            start.get_or_insert(at);
        }
    }
    if let Some(begin) = start {
        tokens.push((begin, query.len()));
    }
    tokens
}

fn regex_end(source: &str) -> Option<usize> {
    let rest = source.strip_prefix('/')?;
    if !rest
        .chars()
        .next()
        .is_some_and(|c| !c.is_whitespace() && c != '/')
    {
        return None;
    }
    closing_slash(rest).map(|at| 1 + at + 1)
}

/// Length through a balanced closing ], including initial literal ] and nested
/// Rust/POSIX classes. Shared by simple regex parsing and directory separators.
fn class_end(rest: &str) -> Option<usize> {
    let mut depth = 1usize;
    let mut escaped = false;
    let mut first = true;
    for (at, scalar) in rest.char_indices() {
        if !escaped {
            if scalar == '[' {
                depth += 1;
            }
            if scalar == ']' && !first {
                depth -= 1;
                if depth == 0 {
                    return Some(at + 1);
                }
            }
        }
        if !(first && scalar == '^') {
            first = false;
        }
        escaped = !escaped && scalar == '\\';
    }
    None
}

pub(crate) fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            } else {
                out.push(c);
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn closing_slash(text: &str) -> Option<usize> {
    let mut escaped = false;
    for (at, c) in text.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if c == '\\' {
            escaped = true;
        } else if c == '/' {
            return Some(at);
        }
    }
    None
}

fn is_escaped(text: &str, byte: usize) -> bool {
    text[..byte]
        .bytes()
        .rev()
        .take_while(|c| *c == b'\\')
        .count()
        % 2
        == 1
}

fn parse_term(text: String) -> Term {
    parse_term_at(text, 0)
}

fn parse_term_at(text: String, depth: usize) -> Term {
    if depth >= 64 && text.starts_with(['!', '&']) && text.len() > 1 {
        return Term::Invalid("A term supports at most 64 annotation/negation wrappers".into());
    }
    if text.len() == 1 && "!&'=^,~".contains(text.as_str()) {
        return Term::Ignore;
    }
    if let Some(rest) = text.strip_prefix('!') {
        let term = match parse_term_at(rest.to_owned(), depth + 1) {
            Term::Bare(text) => Term::Literal(unescape(&text)),
            term => term,
        };
        return Term::Not(Box::new(term));
    }
    if let Some(rest) = text.strip_prefix('&') {
        return Term::Annotation(Box::new(parse_term_at(rest.to_owned(), depth + 1)));
    }
    if let Some(rest) = text.strip_prefix('=') {
        return Term::Literal(unescape(rest));
    }
    if let Some(rest) = text.strip_prefix('\'') {
        return match rest.strip_suffix('\'') {
            Some(inner) if !is_escaped(rest, rest.len() - 1) => Term::Boundary(unescape(inner)),
            _ => Term::Literal(unescape(rest)),
        };
    }
    if let Some(rest) = text.strip_prefix('~') {
        return Term::Fuzzy(unescape(rest));
    }
    if let Some(rest) = text.strip_prefix(',') {
        return Term::Initialism(unescape(rest));
    }
    if text.starts_with("//") {
        return Term::Literal(unescape(&text));
    }
    if text.starts_with('/')
        && !text.starts_with("//")
        && text.chars().nth(1).is_some_and(|c| !c.is_whitespace())
    {
        let mut escaped = false;
        for (at, c) in text.char_indices().skip(1) {
            if escaped {
                escaped = false;
                continue;
            }
            if c == '\\' {
                escaped = true;
                continue;
            }
            if c == '/' {
                let flags = &text[at + 1..];
                if flags.chars().any(|c| !"imsx".contains(c)) {
                    return Term::Invalid(format!("Unsupported regex flags: {flags}"));
                }
                return Term::Regex {
                    pattern: text[1..at].replace(r"\/", "/"),
                    flags: flags.into(),
                };
            }
        }
        return Term::Literal(unescape(&text));
    }
    let prefix = text.starts_with('^');
    let suffix = text.ends_with('$') && !is_escaped(&text, text.len() - 1);
    if prefix || suffix {
        let inner = &text[usize::from(prefix)..text.len() - usize::from(suffix)];
        return match (prefix, suffix) {
            (true, true) => Term::FullLine(unescape(inner)),
            (true, false) => Term::Prefix(unescape(inner)),
            _ => Term::Suffix(unescape(inner)),
        };
    }
    Term::Bare(text)
}

/// Bare regex grammar: dots with optional * or ?, classes and escaped literals.
/// Other regex punctuation is literal; full regex syntax requires /.../.
pub(crate) fn simple_regex(text: &str) -> Option<String> {
    let mut escaped = false;
    let mut special = false;
    for c in text.chars() {
        if escaped {
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == '.' || c == '[' {
            special = true;
            break;
        }
    }
    if !special {
        return None;
    }
    let mut pattern = String::with_capacity(text.len().saturating_mul(2));
    let mut chars = text.char_indices().peekable();
    let mut special = false;
    while let Some((at, scalar)) = chars.next() {
        match scalar {
            '\\' => {
                let (_, next) = chars.next()?;
                push_literal(&mut pattern, next);
            }
            '.' => {
                special = true;
                pattern.push('.');
                if let Some((_, scalar @ ('*' | '?'))) = chars.peek().copied() {
                    pattern.push(scalar);
                    chars.next();
                }
            }
            '[' => {
                special = true;
                let end = at + 1 + class_end(&text[at + 1..])?;
                pattern.push_str(&text[at..end]);
                while chars.peek().is_some_and(|(at, _)| *at < end) {
                    chars.next();
                }
            }
            _ => push_literal(&mut pattern, scalar),
        }
    }
    special.then_some(pattern)
}

pub(super) fn push_literal(pattern: &mut String, scalar: char) {
    if regex_syntax::is_meta_character(scalar) {
        pattern.push('\\');
    }
    pattern.push(scalar);
}
