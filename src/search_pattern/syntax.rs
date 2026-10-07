//! Parsed lexical predicates shared by candidate matching and content backends.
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
    Invalid(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Query {
    /// AND of groups, each containing OR alternatives.
    pub groups: Vec<Vec<Term>>,
}

impl Query {
    pub fn parse(query: &str) -> Self {
        let tokens = tokenize(query);
        let mut groups: Vec<Vec<Term>> = Vec::new();
        let mut alternative = false;
        for token in tokens {
            if token == "|" {
                alternative = true;
            } else {
                let term = parse_term(token);
                if alternative && !groups.is_empty() {
                    groups.last_mut().unwrap().push(term);
                } else {
                    groups.push(vec![term]);
                }
                alternative = false;
            }
        }
        Self { groups }
    }
}

fn tokenize(query: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut token = String::with_capacity(query.len());
    let mut regex = false;
    let mut escaped = false;
    for (at, c) in query.char_indices() {
        if escaped {
            // Preserve syntax escaping: forced literal decoding happens later.
            token.push('\\');
            token.push(c);
            escaped = false;
            continue;
        }
        if c == '\\' {
            escaped = true;
            continue;
        }
        if c == '/' {
            if regex {
                regex = false;
            } else if token.chars().all(|c| matches!(c, '!' | '&')) {
                let rest = &query[at + 1..];
                if rest
                    .chars()
                    .next()
                    .is_some_and(|c| !c.is_whitespace() && c != '/')
                    && closing_slash(rest).is_some()
                {
                    regex = true;
                }
            }
        }
        if !regex && (c.is_whitespace() || c == '|') {
            if !token.is_empty() {
                tokens.push(std::mem::take(&mut token));
            }
            if c == '|' {
                tokens.push("|".into());
            }
        } else {
            token.push(c);
        }
    }
    if escaped {
        token.push('\\');
    }
    if !token.is_empty() {
        tokens.push(token);
    }
    tokens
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
    let mut chars = text.chars().peekable();
    let mut special = false;
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                let next = chars.next()?;
                push_literal(&mut pattern, next);
            }
            '.' => {
                special = true;
                pattern.push('.');
                if let Some(c @ ('*' | '?')) = chars.peek().copied() {
                    pattern.push(c);
                    chars.next();
                }
            }
            '[' => {
                special = true;
                pattern.push('[');
                let mut depth = 1usize;
                let mut escaped = false;
                let mut first = true;
                for c in chars.by_ref() {
                    pattern.push(c);
                    if !escaped {
                        if c == '[' {
                            depth += 1;
                        }
                        if c == ']' && !first {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                    }
                    if !(first && c == '^') {
                        first = false;
                    }
                    escaped = !escaped && c == '\\';
                }
                if depth != 0 {
                    return None;
                }
            }
            _ => push_literal(&mut pattern, c),
        }
    }
    special.then_some(pattern)
}

fn push_literal(pattern: &mut String, scalar: char) {
    if regex_syntax::is_meta_character(scalar) {
        pattern.push('\\');
    }
    pattern.push(scalar);
}
