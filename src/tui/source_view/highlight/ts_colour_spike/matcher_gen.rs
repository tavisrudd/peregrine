//! C641 spike, test-only: generate matching code from a highlight query.
//!
//! The generator reads a highlight query into steps (a node kind or
//! anonymous token, its field in its parent, its ordered child steps, its
//! captures and the text predicates on them), checks that every pattern is
//! inside the supported subset, and writes a Rust module whose `visit`
//! dispatches on a node's kind ID and checks, for each pattern that can
//! capture that node, the ancestors' kinds and fields, the ordered sibling
//! steps and the predicates, through [`super::matcher_runtime`]. Kind and
//! field IDs are resolved against the linked grammar when the module is
//! generated; `c641_generated_is_fresh` regenerates it and fails when the
//! checked-in module differs, so a grammar or query change cannot go stale.
//!
//! ```sh
//! # regenerate the checked-in Rust matcher
//! OV_C641_WRITE=1 scripts/guarded-cargo test c641_generate -- --ignored
//! # the supported subset over every grammar crate's highlight query
//! scripts/guarded-cargo test c641_survey -- --ignored --nocapture
//! ```

use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, HashMap},
    fmt::Write as _,
    ops::Range,
    path::PathBuf,
    time::{Duration, Instant},
};

use regex_syntax::hir::{Class, Hir, HirKind, Look};
use syntect::highlighting::Theme;
use tree_sitter::{Language, Parser, Query, QueryCursor, StreamingIterator, Tree};

use super::{
    matcher_runtime, ms, partial, query_tokens, rust_full_query, rust_parser, split_patterns, time,
    Assets, Colouring, Palette, QueryToken, WindowRule, LOOKBACK, VIEW_ROWS,
};

// ---------------------------------------------------------------------------
// The query, read into steps.

/// What a step matches.
#[derive(Clone, Debug, PartialEq)]
enum StepKind {
    /// `(kind)`
    Named(String),
    /// `"token"`
    Anonymous(String),
    /// `(_)`
    AnyNamed,
    /// `_`
    Any,
}

/// A text predicate on the node a step matched.
#[derive(Clone, Debug, PartialEq)]
enum Predicate {
    /// `#match?` (or `#not-match?` when not positive).
    Match { regex: String, positive: bool },
    /// `#eq?` with a literal (or `#not-eq?`).
    Eq { text: String, positive: bool },
    /// `#any-of?` (or `#not-any-of?`).
    AnyOf { texts: Vec<String>, positive: bool },
}

/// One step of an expanded pattern: no alternations or quantifiers left.
#[derive(Clone, Debug, PartialEq)]
struct Step {
    kind: StepKind,
    field: Option<String>,
    /// `!field`: the node has no child in these fields.
    negated: Vec<String>,
    children: Vec<Step>,
    captures: Vec<String>,
    predicates: Vec<Predicate>,
}

/// A query language feature a pattern uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Feature {
    // Supported, and checked against `Query` by the Rust oracle.
    /// `field: (kind)`
    Field,
    /// A step with a child step.
    Child,
    /// A step with two or more child steps (ordered siblings).
    Siblings,
    /// `[a b]`
    Alternation,
    /// `((a) (#pred))`
    Grouping,
    /// A pattern that captures more than one node.
    MultiCapture,
    /// `#match?` / `#not-match?`
    Match,
    /// `#eq?` / `#not-eq?` with a literal
    Eq,
    /// `#any-of?` / `#not-any-of?`
    AnyOf,
    // Supported: `QueryCursor` does not evaluate them either.
    /// `#set!`, `#is?`, `#is-not?` and unknown predicates.
    IgnoredPredicate,
    // Generated, but no oracle has checked them yet.
    /// `(a)?` and `(a)*` (expanded into with and without).
    Optional,
    /// `(a)+` and `(a)*` on steps without predicates.
    Repeat,
    /// `(_)` and `_`
    Wildcard,
    /// `!field`
    NegatedField,
    // Outside the subset: such a query falls back to `Query`.
    /// `.` anchors
    Anchor,
    /// A top-level sequence of sibling patterns.
    TopLevelSequence,
    /// `(supertype/kind)`
    Supertype,
    /// `(ERROR)` or `(MISSING)`
    ErrorOrMissing,
    /// `#eq?` between two captures
    CaptureEq,
    /// `#any-match?` and the other `any-` forms
    AnyForm,
    /// A predicate on a repeated capture (all its nodes must pass)
    RepeatPredicate,
    /// A capture or field on an alternation or group of several steps
    SequenceCapture,
}

impl Feature {
    fn supported(self) -> bool {
        self < Feature::Anchor
    }

    fn checked(self) -> bool {
        self < Feature::Optional
    }
}

/// One top-level pattern, expanded.
#[derive(Debug)]
struct Pattern {
    text: String,
    branches: Vec<Step>,
    features: BTreeSet<Feature>,
    /// The longest chain of steps from the pattern's root to a capture.
    depth: usize,
}

impl Pattern {
    fn supported(&self) -> bool {
        self.features.iter().all(|feature| feature.supported())
    }
}

#[derive(Clone, Debug)]
enum Item {
    Node {
        kind: StepKind,
        children: Vec<Child>,
        negated: Vec<String>,
    },
    Alternation(Vec<Child>),
    Group(Vec<Child>),
}

#[derive(Clone, Debug)]
struct Child {
    item: Item,
    field: Option<String>,
    quantifier: Option<char>,
    captures: Vec<String>,
}

#[derive(Clone, Debug)]
enum Arg {
    Capture(String),
    Text(String),
}

struct PatternParser<'a> {
    tokens: Vec<QueryToken<'a>>,
    at: usize,
    features: BTreeSet<Feature>,
    predicates: Vec<(String, Vec<Arg>)>,
    /// Captures inside a `*` or `+` step.
    repeated: BTreeSet<String>,
}

impl<'a> PatternParser<'a> {
    fn peek(&self) -> Option<&QueryToken<'a>> {
        self.tokens.get(self.at)
    }

    fn next(&mut self) -> &QueryToken<'a> {
        self.at += 1;
        &self.tokens[self.at - 1]
    }

    fn peek_word(&self) -> Option<&'a str> {
        match self.peek() {
            Some(QueryToken::Word(word)) => Some(word),
            _ => None,
        }
    }

    fn child(&mut self) -> Child {
        let field = match self.peek_word() {
            Some(word) if word.ends_with(':') => {
                self.at += 1;
                self.features.insert(Feature::Field);
                Some(word.trim_end_matches(':').to_owned())
            }
            _ => None,
        };
        let item = self.item();
        let quantifier = match self.peek_word() {
            Some(word @ ("?" | "*" | "+")) => {
                self.at += 1;
                word.chars().next()
            }
            _ => None,
        };
        let mut captures = Vec::new();
        while let Some(QueryToken::Capture(name)) = self.peek() {
            captures.push(name.to_string());
            self.at += 1;
        }
        let child = Child {
            item,
            field,
            quantifier,
            captures,
        };
        if matches!(quantifier, Some('*' | '+')) {
            let mut names = Vec::new();
            child_captures(&child, &mut names);
            self.repeated.extend(names);
        }
        child
    }

    fn item(&mut self) -> Item {
        match self.next() {
            QueryToken::Str(text) => {
                let text = text.clone();
                self.node_kind(StepKind::Anonymous(text))
            }
            QueryToken::Word("_") => {
                self.features.insert(Feature::Wildcard);
                self.node_kind(StepKind::Any)
            }
            QueryToken::Open('[') => {
                self.features.insert(Feature::Alternation);
                let mut alternatives = Vec::new();
                while !matches!(self.peek(), Some(QueryToken::Close(']'))) {
                    alternatives.push(self.child());
                }
                self.at += 1;
                Item::Alternation(alternatives)
            }
            QueryToken::Open('(') => match self.peek_word() {
                Some(word) if !word.starts_with('#') && !word.ends_with(':') && word != "." => {
                    self.at += 1;
                    let kind = match word {
                        "_" => {
                            self.features.insert(Feature::Wildcard);
                            StepKind::AnyNamed
                        }
                        "ERROR" | "MISSING" => {
                            self.features.insert(Feature::ErrorOrMissing);
                            StepKind::Named(word.to_owned())
                        }
                        _ if word.contains('/') => {
                            self.features.insert(Feature::Supertype);
                            StepKind::Named(word.to_owned())
                        }
                        _ => StepKind::Named(word.to_owned()),
                    };
                    let (children, negated) = self.body();
                    Item::Node {
                        kind,
                        children,
                        negated,
                    }
                }
                _ => {
                    self.features.insert(Feature::Grouping);
                    let (children, negated) = self.body();
                    assert!(negated.is_empty(), "negated field in a group");
                    Item::Group(children)
                }
            },
            other => panic!("unexpected query token {other:?}"),
        }
    }

    fn node_kind(&self, kind: StepKind) -> Item {
        Item::Node {
            kind,
            children: Vec::new(),
            negated: Vec::new(),
        }
    }

    /// The children of a node or group up to its closing parenthesis, with
    /// predicates and negated fields set aside.
    fn body(&mut self) -> (Vec<Child>, Vec<String>) {
        let (mut children, mut negated) = (Vec::new(), Vec::new());
        loop {
            match self.peek() {
                Some(QueryToken::Close(')')) => {
                    self.at += 1;
                    return (children, negated);
                }
                Some(QueryToken::Word(".")) => {
                    self.features.insert(Feature::Anchor);
                    self.at += 1;
                }
                Some(QueryToken::Word(word)) if word.starts_with('!') => {
                    negated.push(word[1..].to_owned());
                    self.features.insert(Feature::NegatedField);
                    self.at += 1;
                }
                Some(QueryToken::Open('(')) if self.predicate_follows() => self.predicate(),
                _ => children.push(self.child()),
            }
        }
    }

    /// Whether the parenthesis at the cursor opens a `(#predicate ...)`.
    fn predicate_follows(&self) -> bool {
        matches!(
            self.tokens.get(self.at + 1),
            Some(QueryToken::Word(word)) if word.starts_with('#')
        )
    }

    fn predicate(&mut self) {
        self.at += 1;
        let QueryToken::Word(name) = *self.next() else {
            unreachable!()
        };
        let mut args = Vec::new();
        loop {
            match self.next() {
                QueryToken::Close(')') => break,
                QueryToken::Capture(capture) => args.push(Arg::Capture(capture.to_string())),
                QueryToken::Str(text) => args.push(Arg::Text(text.clone())),
                QueryToken::Word(word) => args.push(Arg::Text(word.to_string())),
                other => panic!("unexpected predicate token {other:?}"),
            }
        }
        self.predicates.push((name[1..].to_owned(), args));
    }
}

fn child_captures(child: &Child, out: &mut Vec<String>) {
    out.extend(child.captures.iter().cloned());
    match &child.item {
        Item::Node { children, .. } | Item::Alternation(children) | Item::Group(children) => {
            for child in children {
                child_captures(child, out);
            }
        }
    }
}

/// Every way `child` can match, each a sequence of steps.
fn expand_child(child: &Child, features: &mut BTreeSet<Feature>) -> Vec<Vec<Step>> {
    let mut ways: Vec<Vec<Step>> = match &child.item {
        Item::Node {
            kind,
            children,
            negated,
        } => expand_sequence(children, features)
            .into_iter()
            .map(|children| {
                vec![Step {
                    kind: kind.clone(),
                    field: child.field.clone(),
                    negated: negated.clone(),
                    children,
                    captures: child.captures.clone(),
                    predicates: Vec::new(),
                }]
            })
            .collect(),
        Item::Alternation(children) | Item::Group(children) => {
            let ways = if let Item::Alternation(_) = child.item {
                children
                    .iter()
                    .flat_map(|alternative| expand_child(alternative, features))
                    .collect()
            } else {
                expand_sequence(children, features)
            };
            ways.into_iter()
                .map(|mut way| {
                    if child.field.is_some() || !child.captures.is_empty() {
                        if way.len() == 1 {
                            if child.field.is_some() {
                                way[0].field = child.field.clone();
                            }
                            way[0].captures.extend(child.captures.iter().cloned());
                        } else {
                            features.insert(Feature::SequenceCapture);
                        }
                    }
                    way
                })
                .collect()
        }
    };
    match child.quantifier {
        Some('?') => {
            features.insert(Feature::Optional);
            ways.push(Vec::new());
        }
        Some('*') => {
            features.insert(Feature::Optional);
            features.insert(Feature::Repeat);
            ways.push(Vec::new());
        }
        Some('+') => {
            features.insert(Feature::Repeat);
        }
        _ => {}
    }
    ways
}

fn expand_sequence(children: &[Child], features: &mut BTreeSet<Feature>) -> Vec<Vec<Step>> {
    let mut ways = vec![Vec::new()];
    for child in children {
        let options = expand_child(child, features);
        ways = ways
            .iter()
            .flat_map(|way| {
                options.iter().map(move |option| {
                    let mut way = way.clone();
                    way.extend(option.iter().cloned());
                    way
                })
            })
            .collect();
    }
    ways
}

fn attach(step: &mut Step, capture: &str, predicate: &Predicate) {
    if step.captures.iter().any(|name| name == capture) {
        step.predicates.push(predicate.clone());
    }
    for child in &mut step.children {
        attach(child, capture, predicate);
    }
}

/// Feature flags and depth of an expanded step tree.
fn shape(step: &Step, features: &mut BTreeSet<Feature>, captured: &mut usize) -> usize {
    if !step.children.is_empty() {
        features.insert(Feature::Child);
    }
    if step.children.len() > 1 {
        features.insert(Feature::Siblings);
    }
    *captured += usize::from(!step.captures.is_empty());
    let below = step
        .children
        .iter()
        .map(|child| shape(child, features, captured))
        .max()
        .unwrap_or(0);
    below + 1
}

fn parse_pattern(text: &str) -> Pattern {
    let mut parser = PatternParser {
        tokens: query_tokens(text),
        at: 0,
        features: BTreeSet::new(),
        predicates: Vec::new(),
        repeated: BTreeSet::new(),
    };
    let mut top = parser.child();
    assert_eq!(parser.at, parser.tokens.len(), "one pattern: {text}");
    // `((kind) @c (#pred))`: a group of one item is that item.
    if let Item::Group(children) = &top.item {
        if children.len() == 1 && top.captures.is_empty() && top.quantifier.is_none() {
            top = children[0].clone();
        } else if children.len() > 1 {
            parser.features.insert(Feature::TopLevelSequence);
        }
    }
    let mut features = parser.features;
    let mut branches = Vec::new();
    for way in expand_child(&top, &mut features) {
        match <[Step; 1]>::try_from(way) {
            Ok([step]) => branches.push(step),
            Err(_) => {
                features.insert(Feature::TopLevelSequence);
            }
        }
    }
    for (name, args) in &parser.predicates {
        let predicate = match (name.as_str(), args.as_slice()) {
            ("match?" | "not-match?", [Arg::Capture(capture), Arg::Text(regex)]) => Some((
                capture,
                Feature::Match,
                Predicate::Match {
                    regex: regex.clone(),
                    positive: name == "match?",
                },
            )),
            ("eq?" | "not-eq?", [Arg::Capture(capture), Arg::Text(text)]) => Some((
                capture,
                Feature::Eq,
                Predicate::Eq {
                    text: text.clone(),
                    positive: name == "eq?",
                },
            )),
            ("eq?" | "not-eq?", [Arg::Capture(_), Arg::Capture(_)]) => {
                features.insert(Feature::CaptureEq);
                None
            }
            ("any-of?" | "not-any-of?", [Arg::Capture(capture), rest @ ..]) => Some((
                capture,
                Feature::AnyOf,
                Predicate::AnyOf {
                    texts: rest
                        .iter()
                        .map(|arg| match arg {
                            Arg::Text(text) => text.clone(),
                            Arg::Capture(_) => panic!("#any-of? takes literals"),
                        })
                        .collect(),
                    positive: name == "any-of?",
                },
            )),
            (name, _) if name.starts_with("any-") => {
                features.insert(Feature::AnyForm);
                None
            }
            _ => {
                features.insert(Feature::IgnoredPredicate);
                None
            }
        };
        if let Some((capture, feature, predicate)) = predicate {
            features.insert(feature);
            if parser.repeated.contains(capture) {
                features.insert(Feature::RepeatPredicate);
            }
            for branch in &mut branches {
                attach(branch, capture, &predicate);
            }
        }
    }
    let mut depth = 0;
    for branch in &branches {
        let mut captured = 0;
        depth = depth.max(shape(branch, &mut features, &mut captured));
        if captured > 1 {
            features.insert(Feature::MultiCapture);
        }
    }
    Pattern {
        text: text.to_owned(),
        branches,
        features,
        depth,
    }
}

/// Every pattern of `query`, in `Query`'s pattern order.
fn parse_query(query: &str) -> Vec<Pattern> {
    split_patterns(query)
        .iter()
        .map(|pattern| parse_pattern(pattern.text))
        .collect()
}

/// Capture names in `Query`'s order: first appearance in the text.
fn capture_names(query: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for pattern in split_patterns(query) {
        let mut in_predicate = 0usize;
        for token in query_tokens(pattern.text) {
            match token {
                QueryToken::Word(word) if word.starts_with('#') => in_predicate += 1,
                QueryToken::Close(')') if in_predicate > 0 => in_predicate -= 1,
                QueryToken::Capture(name)
                    if in_predicate == 0 && !names.iter().any(|known| known == name) =>
                {
                    names.push(name.to_owned())
                }
                _ => {}
            }
        }
    }
    names
}

// ---------------------------------------------------------------------------
// `#match?` regexes, translated into byte steps.

/// The words of a regex of the form `^(word|word|...)$` with ASCII literal
/// words, which matches exactly the texts equal to one of them.
fn regex_words(pattern: &str) -> Option<Vec<String>> {
    let hir = regex_syntax::ParserBuilder::new()
        .build()
        .parse(pattern)
        .ok()?;
    let HirKind::Concat(parts) = hir.kind() else {
        return None;
    };
    let [start, middle, end] = parts.as_slice() else {
        return None;
    };
    if !matches!(start.kind(), HirKind::Look(Look::Start))
        || !matches!(end.kind(), HirKind::Look(Look::End))
    {
        return None;
    }
    let middle = match middle.kind() {
        HirKind::Capture(capture) => &capture.sub,
        _ => middle,
    };
    let literal = |hir: &Hir| match hir.kind() {
        HirKind::Literal(literal) if literal.0.is_ascii() => {
            Some(String::from_utf8(literal.0.to_vec()).expect("ASCII"))
        }
        _ => None,
    };
    match middle.kind() {
        HirKind::Alternation(branches) => branches.iter().map(literal).collect(),
        _ => literal(middle).map(|word| vec![word]),
    }
}

/// The generated test that `node`'s text is one of `words`.
fn words_test(words: &[String], node: &str) -> String {
    format!(
        "matches!(w.text({node}), {})",
        words
            .iter()
            .map(|word| format!("b{word:?}"))
            .collect::<Vec<_>>()
            .join(" | ")
    )
}

/// A regex as the generated module's `Re` steps, or `None` when it is
/// outside the translatable subset (it is then compiled on first use).
fn translate_regex(pattern: &str) -> Option<(String, bool)> {
    // `regex::bytes::Regex::new`'s defaults: Unicode classes.
    let hir = regex_syntax::ParserBuilder::new()
        .build()
        .parse(pattern)
        .ok()?;
    let mut atoms = Vec::new();
    let mut ascii_only = true;
    translate_hir(&hir, &mut atoms, &mut ascii_only)?;
    Some((format!("&[{}]", atoms.join(", ")), ascii_only))
}

fn set_atom(bits: u128, min: u32, max: u32) -> String {
    format!("Atom::Set {{ bits: {bits:#x}, min: {min}, max: {max} }}")
}

/// One repeatable byte set: a one-byte literal or a class.
fn byte_set(hir: &Hir, ascii_only: &mut bool) -> Option<u128> {
    match hir.kind() {
        HirKind::Literal(literal) if literal.0.len() == 1 && literal.0[0] < 128 => {
            Some(1u128 << literal.0[0])
        }
        HirKind::Class(Class::Unicode(class)) => {
            let mut bits = 0u128;
            for range in class.iter() {
                for code in range.start() as u32..=(range.end() as u32).min(127) {
                    bits |= 1u128 << code;
                }
                if range.end() as u32 > 127 {
                    *ascii_only = false;
                }
            }
            Some(bits)
        }
        HirKind::Class(Class::Bytes(class)) => {
            let mut bits = 0u128;
            for range in class.iter() {
                if range.end() > 127 {
                    return None;
                }
                for code in range.start()..=range.end() {
                    bits |= 1u128 << code;
                }
            }
            Some(bits)
        }
        _ => None,
    }
}

fn translate_hir(hir: &Hir, atoms: &mut Vec<String>, ascii_only: &mut bool) -> Option<()> {
    match hir.kind() {
        HirKind::Empty => {}
        HirKind::Literal(literal) => {
            for byte in literal.0.iter() {
                if *byte >= 128 {
                    return None;
                }
                atoms.push(set_atom(1u128 << byte, 1, 1));
            }
        }
        HirKind::Class(_) => atoms.push(set_atom(byte_set(hir, ascii_only)?, 1, 1)),
        HirKind::Look(Look::Start) => atoms.push("Atom::Start".to_owned()),
        HirKind::Look(Look::End) => atoms.push("Atom::End".to_owned()),
        HirKind::Look(_) => return None,
        HirKind::Repetition(repetition) => {
            let bits = byte_set(&repetition.sub, ascii_only)?;
            atoms.push(set_atom(
                bits,
                repetition.min,
                repetition.max.unwrap_or(u32::MAX),
            ));
        }
        HirKind::Capture(capture) => translate_hir(&capture.sub, atoms, ascii_only)?,
        HirKind::Concat(parts) => {
            for part in parts {
                translate_hir(part, atoms, ascii_only)?;
            }
        }
        HirKind::Alternation(_) => return None,
    }
    Some(())
}

// ---------------------------------------------------------------------------
// The generator.

struct Generator<'l> {
    language: &'l Language,
    /// Function bodies, deduplicated: body → name.
    functions: HashMap<String, String>,
    order: Vec<(String, String)>,
    regexes: Vec<(String, Option<(String, bool)>)>,
    /// Every kind and field resolved, for the module's ID tables.
    kinds: RefCell<BTreeSet<(String, bool, u16)>>,
    fields: RefCell<BTreeSet<(String, u16)>>,
}

impl Generator<'_> {
    fn kind_id(&self, name: &str, named: bool) -> u16 {
        let id = self.language.id_for_node_kind(name, named);
        assert!(
            id != 0,
            "kind {name:?} (named {named}) is not in the grammar"
        );
        self.kinds.borrow_mut().insert((name.to_owned(), named, id));
        id
    }

    fn field_id(&self, name: &str) -> u16 {
        let id = self
            .language
            .field_id_for_name(name)
            .unwrap_or_else(|| panic!("field {name:?} is not in the grammar"))
            .get();
        self.fields.borrow_mut().insert((name.to_owned(), id));
        id
    }

    /// The condition that a node (an expression of type `Node`) is of
    /// `kind`, or `None` for `_`.
    fn kind_test(&self, kind: &StepKind, node: &str) -> Option<String> {
        match kind {
            StepKind::Named(name) => Some(format!(
                "{node}.kind_id() == {} /* {name} */",
                self.kind_id(name, true)
            )),
            StepKind::Anonymous(name) => Some(format!(
                "{node}.kind_id() == {} /* {name:?} */",
                self.kind_id(name, false)
            )),
            StepKind::AnyNamed => Some(format!("{node}.is_named()")),
            StepKind::Any => None,
        }
    }

    fn function(&mut self, prefix: &str, signature: &str, body: String) -> String {
        if let Some(name) = self.functions.get(&body) {
            return name.clone();
        }
        let name = format!("{prefix}{}", self.order.len());
        let code = format!("fn {name}<'t>({signature}) -> bool {{\n    {body}\n}}\n");
        self.functions.insert(body, name.clone());
        self.order.push((name.clone(), code));
        name
    }

    fn regex(&mut self, pattern: &str) -> String {
        let index = match self.regexes.iter().position(|(known, _)| known == pattern) {
            Some(index) => index,
            None => {
                self.regexes
                    .push((pattern.to_owned(), translate_regex(pattern)));
                self.regexes.len() - 1
            }
        };
        format!("RE_{index}")
    }

    /// Conditions on `node` from a step's own content: negated fields,
    /// predicates and child steps. With `fixed`, child step `index` is
    /// already matched by the node expression given.
    fn content(&mut self, step: &Step, node: &str, fixed: Option<(usize, &str)>) -> Vec<String> {
        let mut tests = Vec::new();
        for field in &step.negated {
            tests.push(format!(
                "{node}.child_by_field_id({}).is_none()",
                self.field_id(field)
            ));
        }
        for predicate in &step.predicates {
            let (test, positive) = match predicate {
                Predicate::Match { regex, positive } => match regex_words(regex) {
                    // `^(a|b|c)$` is a list of words: compare bytes.
                    Some(words) => (words_test(&words, node), *positive),
                    None => (
                        format!("{}.is_match(w.text({node}))", self.regex(regex)),
                        *positive,
                    ),
                },
                Predicate::Eq { text, positive } => {
                    (format!("w.text({node}) == {text:?}.as_bytes()"), *positive)
                }
                Predicate::AnyOf { texts, positive } => (
                    format!(
                        "[{}].contains(&w.text({node}))",
                        texts
                            .iter()
                            .map(|text| format!("{text:?}.as_bytes()"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                    *positive,
                ),
            };
            tests.push(if positive { test } else { format!("!{test}") });
        }
        let others = step.children.len() - usize::from(fixed.is_some());
        if others > 0 {
            let steps: Vec<String> = step
                .children
                .iter()
                .enumerate()
                .map(|(index, child)| match fixed {
                    // Never called: the fixed child is matched already.
                    Some((fixed, _)) if fixed == index => "step_never".to_owned(),
                    _ => self.child_step(child),
                })
                .collect();
            let fixed = match fixed {
                Some((index, child)) => format!("Some(({index}, {child}))"),
                None => "None".to_owned(),
            };
            tests.push(format!(
                "children_match(w, {node}, &[{}], {fixed})",
                steps.join(", ")
            ));
        }
        tests
    }

    /// A function testing one child against `step`.
    fn child_step(&mut self, step: &Step) -> String {
        let mut tests: Vec<String> = self.kind_test(&step.kind, "f.node").into_iter().collect();
        if let Some(field) = &step.field {
            tests.push(format!("f.field == {} /* {field} */", self.field_id(field)));
        }
        tests.extend(self.content(step, "f.node", None));
        let body = if tests.is_empty() {
            "true".to_owned()
        } else {
            tests.join("\n        && ")
        };
        self.function("step_", "w: &mut Walk<'t>, f: Frame<'t>", body)
    }

    /// The conditions for capturing the visited node, which matched the last
    /// step of `path` (root first), apart from its kind.
    fn rule(&mut self, path: &[&Step]) -> Vec<String> {
        // Kinds and fields first: they are cheap and rule out most nodes.
        let depth = path.len() - 1;
        let mut tests = Vec::new();
        for up in 1..=depth {
            let child = path[depth - up + 1];
            let parent = path[depth - up];
            if let Some(field) = &child.field {
                tests.push(format!(
                    "w.field({}) == {} /* {field} */",
                    up - 1,
                    self.field_id(field)
                ));
            }
            match &parent.kind {
                StepKind::Named(name) => tests.push(format!(
                    "w.kind({up}) == {} /* {name} */",
                    self.kind_id(name, true)
                )),
                StepKind::Anonymous(name) => tests.push(format!(
                    "w.kind({up}) == {} /* {name:?} */",
                    self.kind_id(name, false)
                )),
                StepKind::AnyNamed => {
                    tests.push(format!("w.up({up}).is_some_and(|n| n.is_named())"))
                }
                StepKind::Any => tests.push(format!("w.up({up}).is_some()")),
            }
        }
        tests.extend(self.content(path[depth], "node", None));
        for up in 1..=depth {
            let child = path[depth - up + 1];
            let parent = path[depth - up];
            let index = parent
                .children
                .iter()
                .position(|step| std::ptr::eq(step, child))
                .expect("child of its parent");
            let node = format!("w.ancestor({up})");
            let below = if up == 1 {
                "node".to_owned()
            } else {
                format!("w.ancestor({})", up - 1)
            };
            tests.extend(self.content(parent, &node, Some((index, &below))));
        }
        tests
    }
}

fn capture_paths<'s>(step: &'s Step, path: &mut Vec<&'s Step>, out: &mut Vec<Vec<&'s Step>>) {
    path.push(step);
    if !step.captures.is_empty() {
        out.push(path.clone());
    }
    for child in &step.children {
        capture_paths(child, path, out);
    }
    path.pop();
}

/// The generated module for `query` against `language`, or the patterns
/// outside the subset.
fn generate(language: &Language, query: &str, source_note: &str) -> Result<String, Vec<String>> {
    let patterns = parse_query(query);
    let outside: Vec<String> = patterns
        .iter()
        .filter(|pattern| !pattern.supported())
        .map(|pattern| format!("{:?}: {}", pattern.features, pattern.text))
        .collect();
    if !outside.is_empty() {
        return Err(outside);
    }
    let names = capture_names(query);
    let mut generator = Generator {
        language,
        functions: HashMap::new(),
        order: Vec::new(),
        regexes: Vec::new(),
        kinds: RefCell::default(),
        fields: RefCell::default(),
    };
    // Rules by the kind ID of the captured node; `None` for wildcards.
    let mut by_kind: BTreeMap<Option<u16>, Vec<String>> = BTreeMap::new();
    let mut kind_names: BTreeMap<u16, String> = BTreeMap::new();
    for (index, pattern) in patterns.iter().enumerate() {
        for branch in &pattern.branches {
            let mut paths = Vec::new();
            capture_paths(branch, &mut Vec::new(), &mut paths);
            for path in paths {
                let step = path[path.len() - 1];
                let kind = match &step.kind {
                    StepKind::Named(name) => Some((generator.kind_id(name, true), name.clone())),
                    StepKind::Anonymous(name) => {
                        Some((generator.kind_id(name, false), format!("{name:?}")))
                    }
                    StepKind::AnyNamed | StepKind::Any => None,
                };
                let mut tests = generator.rule(&path);
                if step.kind == StepKind::AnyNamed {
                    tests.insert(0, "node.is_named()".to_owned());
                }
                let emits: Vec<String> = step
                    .captures
                    .iter()
                    .map(|capture| {
                        let id = names
                            .iter()
                            .position(|name| name == capture)
                            .expect("capture is named");
                        format!("emit(node, {index}, {id}); // @{capture}")
                    })
                    .collect();
                let summary: String = pattern
                    .text
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                let mut rule = format!("// {summary}\n");
                if tests.is_empty() {
                    rule.push_str(&emits.join("\n"));
                } else {
                    let _ = write!(
                        rule,
                        "if {} {{\n    {}\n}}",
                        tests.join("\n    && "),
                        emits.join("\n    ")
                    );
                }
                if let Some((id, name)) = &kind {
                    kind_names.insert(*id, name.clone());
                }
                by_kind
                    .entry(kind.map(|(id, _)| id))
                    .or_default()
                    .push(rule);
            }
        }
    }
    let indent = |text: &str, by: usize| -> String {
        let pad = " ".repeat(by);
        text.lines()
            .map(|line| {
                if line.is_empty() {
                    String::new()
                } else {
                    format!("{pad}{line}")
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let mut out = String::new();
    let _ = writeln!(
        out,
        "//! @generated by `matcher_gen::c641_generate` from {source_note}; do not edit.\n\
         //! Kind and field IDs are the linked grammar's; `c641_generated_is_fresh`\n\
         //! fails when they or the query change.\n\
         \n\
         // Generated code: unused helpers are kept for a uniform shape.\n\
         #![allow(dead_code, unused_variables, clippy::all)]\n\
         \n\
         use std::sync::OnceLock;\n\
         \n\
         use super::matcher_runtime::{{children_match, Atom, Emit, Frame, Re, Walk}};\n"
    );
    let _ = writeln!(out, "/// Capture names, numbered as `Query` numbers them.");
    let _ = writeln!(
        out,
        "pub(super) const CAPTURE_NAMES: &[&str] = &[\n{}\n];\n",
        names
            .iter()
            .map(|name| format!("    {name:?},"))
            .collect::<Vec<_>>()
            .join("\n")
    );
    let _ = writeln!(
        out,
        "pub(super) const PATTERN_COUNT: usize = {};\n",
        patterns.len()
    );
    let _ = writeln!(
        out,
        "/// Captures every pattern makes of the visited node.\n\
         pub(super) fn visit<'t>(w: &mut Walk<'t>, emit: &mut Emit<'_, 't>) {{\n    let node = w.node();"
    );
    if let Some(rules) = by_kind.get(&None) {
        for rule in rules {
            let _ = writeln!(out, "{}", indent(rule, 4));
        }
    }
    let _ = writeln!(out, "    match node.kind_id() {{");
    for (kind, rules) in &by_kind {
        let Some(kind) = kind else { continue };
        let _ = writeln!(out, "        {kind} => {{ // {}", kind_names[kind]);
        for rule in rules {
            let _ = writeln!(out, "{}", indent(rule, 12));
        }
        let _ = writeln!(out, "        }}");
    }
    let _ = writeln!(out, "        _ => {{}}\n    }}\n}}\n");
    let _ = writeln!(
        out,
        "/// Stands for the child step already matched by the visited node or\n\
         /// an ancestor; `children_match` never calls it.\n\
         fn step_never<'t>(_: &mut Walk<'t>, _: Frame<'t>) -> bool {{\n    unreachable!()\n}}\n"
    );
    for (_, code) in &generator.order {
        let _ = writeln!(out, "{code}");
    }
    for (index, (pattern, translated)) in generator.regexes.iter().enumerate() {
        let (atoms, ascii_only, translated) = match translated {
            Some((atoms, ascii_only)) => (atoms.as_str(), *ascii_only, true),
            None => ("&[]", false, false),
        };
        let _ = writeln!(
            out,
            "static RE_{index}: Re = Re {{\n    pattern: {pattern:?},\n    atoms: {atoms},\n    ascii_only: {ascii_only},\n    translated: {translated},\n    fallback: OnceLock::new(),\n}};\n"
        );
    }
    let _ = writeln!(
        out,
        "/// Every kind (name, named, ID) and field (name, ID) the matcher tests.\n\
         pub(super) const KIND_IDS: &[(&str, bool, u16)] = &[\n{}\n];\n\n\
         pub(super) const FIELD_IDS: &[(&str, u16)] = &[\n{}\n];\n",
        generator
            .kinds
            .borrow()
            .iter()
            .map(|(name, named, id)| format!("    ({name:?}, {named}, {id}),"))
            .collect::<Vec<_>>()
            .join("\n"),
        generator
            .fields
            .borrow()
            .iter()
            .map(|(name, id)| format!("    ({name:?}, {id}),"))
            .collect::<Vec<_>>()
            .join("\n")
    );
    while out.ends_with("\n\n") {
        out.pop();
    }
    Ok(out)
}

fn rust_language() -> Language {
    tree_sitter_rust::LANGUAGE.into()
}

fn generate_rust() -> String {
    generate(
        &rust_language(),
        &rust_full_query(),
        "the spike's `RUST_REFINE` and tree-sitter-rust's `HIGHLIGHTS_QUERY`",
    )
    .unwrap_or_else(|outside| panic!("Rust query outside the subset: {outside:#?}"))
}

fn generated_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("src/tui/source_view/highlight/ts_colour_spike/matcher_rust.rs")
}

/// Writes the Rust matcher module when `OV_C641_WRITE` is set.
#[test]
#[ignore = "C641 generator; set OV_C641_WRITE=1 to write the module"]
fn c641_generate() {
    let code = generate_rust();
    if std::env::var_os("OV_C641_WRITE").is_some() {
        std::fs::write(generated_path(), code).expect("module writes");
    } else {
        println!("{code}");
    }
}

/// The checked-in Rust matcher is what the generator writes today.
#[test]
fn c641_generated_is_fresh() {
    let code = generate_rust();
    let current = std::fs::read_to_string(generated_path()).expect("module reads");
    assert!(
        code == current,
        "matcher_rust.rs is stale: OV_C641_WRITE=1 cargo test c641_generate -- --ignored"
    );
}

// ---------------------------------------------------------------------------
// The supported subset over every grammar crate's highlight query.

/// Per grammar: patterns inside the subset, features used, the deepest
/// capture, `#match?` regexes and whether each translates, and the patterns
/// outside the subset. Also checks the reader against `Query`: the same
/// pattern count and capture names for every query.
#[test]
#[ignore = "C641 survey"]
fn c641_survey() {
    for (name, language, query) in super::grammar_queries() {
        if name.contains("injections") {
            continue;
        }
        let compiled = Query::new(&language, &query).expect("query compiles");
        let patterns = parse_query(&query);
        assert_eq!(patterns.len(), compiled.pattern_count(), "{name}");
        assert_eq!(
            capture_names(&query),
            compiled.capture_names().to_vec(),
            "{name}"
        );
        let mut features: BTreeMap<Feature, usize> = BTreeMap::new();
        for pattern in &patterns {
            for feature in &pattern.features {
                *features.entry(*feature).or_default() += 1;
            }
        }
        let inside = patterns
            .iter()
            .filter(|pattern| pattern.supported())
            .count();
        let unchecked = patterns
            .iter()
            .filter(|pattern| pattern.supported())
            .filter(|pattern| pattern.features.iter().any(|feature| !feature.checked()))
            .count();
        let depth = patterns
            .iter()
            .map(|pattern| pattern.depth)
            .max()
            .unwrap_or(0);
        let mut regexes = Vec::new();
        for pattern in &patterns {
            for branch in &pattern.branches {
                collect_regexes(branch, &mut regexes);
            }
        }
        regexes.sort();
        regexes.dedup();
        println!(
            "grammar={name} patterns={} inside={inside} inside_unchecked={unchecked} depth={depth}",
            patterns.len()
        );
        println!("  features={features:?}");
        for regex in regexes {
            let translated = translate_regex(&regex);
            println!(
                "  regex={regex:?} words={} steps={} ascii_only={}",
                regex_words(&regex).is_some(),
                translated.is_some(),
                translated.is_some_and(|(_, ascii)| ascii)
            );
        }
        for pattern in patterns.iter().filter(|pattern| !pattern.supported()) {
            let outside: Vec<&Feature> = pattern
                .features
                .iter()
                .filter(|feature| !feature.supported())
                .collect();
            println!(
                "  outside {outside:?}: {}",
                pattern
                    .text
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
            );
        }
        if std::env::var_os("OV_C641_SHOW").is_some() {
            for pattern in patterns.iter().filter(|pattern| pattern.supported()) {
                let unchecked: Vec<&Feature> = pattern
                    .features
                    .iter()
                    .filter(|feature| !feature.checked())
                    .collect();
                if !unchecked.is_empty() {
                    println!(
                        "  unchecked {unchecked:?}: {}",
                        pattern
                            .text
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ")
                    );
                }
            }
        }
    }
}

fn collect_regexes(step: &Step, out: &mut Vec<String>) {
    for predicate in &step.predicates {
        if let Predicate::Match { regex, .. } = predicate {
            out.push(regex.clone());
        }
    }
    for child in &step.children {
        collect_regexes(child, out);
    }
}

// ---------------------------------------------------------------------------
// The oracle: the generated matcher against the full `Query`.

/// The generated Rust matcher with its capture styles.
struct Generated {
    palette: Palette,
}

impl Generated {
    fn new(theme: &Theme) -> Self {
        Self {
            palette: Palette::new(super::matcher_rust::CAPTURE_NAMES.iter().copied(), theme),
        }
    }

    /// The generated twin of [`Colouring::rows`].
    fn rows(
        &self,
        tree: &Tree,
        source: &[u8],
        base: usize,
        starts: &[usize],
        lines: Range<usize>,
    ) -> Vec<String> {
        self.palette
            .rows(source, base, starts, lines, |range, emit| {
                matcher_runtime::run(
                    tree.root_node(),
                    &source[base..],
                    range,
                    super::matcher_rust::visit,
                    &mut |node, pattern, capture| emit(node.byte_range(), pattern, capture),
                )
            })
    }
}

/// (start, end, pattern, capture) of every capture in a whole tree.
type CaptureSet = BTreeSet<(usize, usize, u32, u32)>;

fn query_captures(query: &Query, tree: &Tree, source: &[u8]) -> CaptureSet {
    let mut cursor = QueryCursor::new();
    let mut set = CaptureSet::new();
    let mut captures = cursor.captures(query, tree.root_node(), source);
    while let Some((hit, index)) = captures.next() {
        let capture = hit.captures[*index];
        set.insert((
            capture.node.start_byte(),
            capture.node.end_byte(),
            hit.pattern_index as u32,
            capture.index,
        ));
    }
    set
}

fn generated_captures(tree: &Tree, source: &[u8]) -> CaptureSet {
    let mut set = CaptureSet::new();
    matcher_runtime::run(
        tree.root_node(),
        source,
        0..usize::MAX,
        super::matcher_rust::visit,
        &mut |node, pattern, capture| {
            set.insert((node.start_byte(), node.end_byte(), pattern, capture));
        },
    );
    set
}

/// Differences between two capture sets, described for a failure message.
fn capture_diff(source: &[u8], expected: &CaptureSet, actual: &CaptureSet) -> Vec<String> {
    let show = |(start, end, pattern, capture): &(usize, usize, u32, u32)| {
        format!(
            "{start}..{end} {:?} pattern {pattern} @{}",
            String::from_utf8_lossy(&source[*start..*end]),
            super::matcher_rust::CAPTURE_NAMES[*capture as usize]
        )
    };
    let missing = expected
        .difference(actual)
        .map(|c| format!("missing {}", show(c)));
    let extra = actual
        .difference(expected)
        .map(|c| format!("extra {}", show(c)));
    missing.chain(extra).take(20).collect()
}

/// Every pattern of the Rust query, and syntax to exercise each one.
const FIXTURE: &str = r##"//! Inner doc.
#![allow(unused)]
/// Outer doc.
/** Block doc. */
/* plain block */
use std::collections::{self, HashMap};
use self::{inner::Thing};
use super::Other;
extern crate alloc;

pub(crate) const MAX_SIZE: usize = 0x10;
static mut COUNTER: u32 = 1;
const NAME: &str = "a\tb";
const RAW: &str = r#"raw"#;
const CHAR: char = 'c';

#[derive(Debug, Default)]
pub struct Point<'a, T> where T: Copy {
    x: f64,
    label: &'a str,
    value: T,
}

enum Shape { Circle(f32), Square { side: u8 } }
union Bits { int: u32, float: f32 }
type Alias = Option<Vec<u8>>;

trait Area {
    fn area(&self) -> f64;
    unsafe fn raw(&mut self);
}

mod inner {
    pub struct Thing;
}

macro_rules! twice {
    ($e:expr) => { $e + $e };
}

impl<'a, T: Copy> Point<'a, T> {
    pub async fn run(self, other: &mut Self) -> Result<(), ()> {
        let mut total = 1 + 2 - 3 * 4;
        total += 1;
        total -= 1;
        let flag = !true && false || 1 == 2 && 3 != 4 && 5 <= 6 && 7 >= 8;
        let close = move |item, ref_count: u32| item;
        let ref alias = total;
        let boxed: Box<dyn Fn()> = Box::new(|| {});
        let ptr = &raw const total;
        let shape = Shape::Circle(1.5);
        let value = Some(Default::default());
        let typed: std::vec::Vec<u8> = Vec::new();
        let deep: a::Mod::Type = a::Mod::Type::make();
        let path = a::Mod::call();
        let generic = parse::<u32>();
        let scoped = std::mem::take::<u32>(&mut 0);
        let method = self.label.parse::<u8>();
        self.value.clone().len();
        other.helper();
        self::inner::helper();
        crate::top();
        println!("{}", twice!(1));
        match shape {
            Shape::Circle(r) => {}
            a::Shape::Square { side } => {}
            _ => {}
        }
        'outer: loop {
            for i in 0..10 {
                if i > 3 { break 'outer; } else { continue; }
            }
            while false {}
        }
        let r = async { 1 }.await;
        let x = total as u64;
        let opt = value?;
        return Ok(());
    }
}

impl Default for Shape where Self: Sized {
    default fn default() -> Self { Shape::Square { side: 0 } }
}

pub extern "C" fn exported() -> i32 { let _ = gen { yield 1; }; 0 }
unsafe impl Send for Bits {}
"##;

/// Rust sources in the normal suite: the fixture, two of the repository's
/// sources, and windows opened inside a block comment and a raw string.
fn quick_sources() -> Vec<(String, Vec<u8>)> {
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let mut sources = vec![("fixture".to_owned(), FIXTURE.as_bytes().to_vec())];
    for file in ["src/tui/faces.rs", "src/xref/locals.rs"] {
        sources.push((
            file.to_owned(),
            std::fs::read(repo.join(file)).expect("source reads"),
        ));
    }
    let code = |name: &str, count: usize| -> String {
        (0..count)
            .map(|i| format!("fn {name}_{i}(value: u32) -> u32 {{\n    let text = \"s{i}\";\n    value + {i} // note\n}}\n"))
            .collect()
    };
    sources.push((
        "block comment".to_owned(),
        format!(
            "{}/*\n{}*/\n{}",
            code("head", 20),
            code("fake", 75),
            code("after", 20)
        )
        .into_bytes(),
    ));
    sources.push((
        "raw string".to_owned(),
        format!(
            "{}const DOC: &str = r#\"\n{}\"#;\n{}",
            code("head", 20),
            code("fake", 75),
            code("after", 20)
        )
        .into_bytes(),
    ));
    sources
}

/// Patterns no test source makes: the crate's all-caps constant pattern,
/// whose regex ends in a stray quote and cannot match.
const NEVER_MATCHED: &[usize] = &[18];

/// The generated matcher's captures and rows equal the full query's: whole
/// files as capture sets, sampled viewports of window parses (all three
/// window rules, so trees with errors too) and whole-tree viewports as rows.
/// Returns the patterns `Query` matched.
fn oracle(
    sources: &[(String, Vec<u8>)],
    step: usize,
    theme: &Theme,
    colouring: &Colouring,
) -> BTreeSet<u32> {
    let generated = Generated::new(theme);
    let mut parser = rust_parser();
    let mut cursor = QueryCursor::new();
    let mut hit = BTreeSet::new();
    for (name, source) in sources {
        let starts = crate::resource::line_starts(source);
        let lines = starts.len();
        let tree = parser.parse(source, None).expect("parse");
        let expected = query_captures(&colouring.query, &tree, source);
        let actual = generated_captures(&tree, source);
        assert!(
            expected == actual,
            "{name}: whole-file captures differ:\n{}",
            capture_diff(source, &expected, &actual).join("\n")
        );
        hit.extend(expected.iter().map(|capture| capture.2));
        let whole = colouring.rows(&tree, source, 0, &starts, 0..lines, &mut cursor);
        assert_eq!(
            whole,
            generated.rows(&tree, source, 0, &starts, 0..lines),
            "{name}: whole-file rows"
        );
        let targets: Vec<usize> = (0..lines.saturating_sub(VIEW_ROWS)).step_by(step).collect();
        let (mut viewports, mut differing) = (0, 0);
        for &target in &targets {
            let view = target..target + VIEW_ROWS;
            assert_eq!(
                colouring.rows(&tree, source, 0, &starts, view.clone(), &mut cursor),
                generated.rows(&tree, source, 0, &starts, view.clone()),
                "{name}: whole-tree viewport at line {}",
                target + 1
            );
            for rule in [WindowRule::Indent, WindowRule::Item, WindowRule::Grow] {
                if target < LOOKBACK && !matches!(rule, WindowRule::Grow) {
                    continue;
                }
                let (window, base, _) =
                    partial(&mut parser, source, &starts, target, view.end, rule);
                let expected =
                    colouring.rows(&window, source, base, &starts, view.clone(), &mut cursor);
                let actual = generated.rows(&window, source, base, &starts, view.clone());
                viewports += 1;
                differing += usize::from(expected != whole[view.clone()]);
                assert_eq!(
                    expected,
                    actual,
                    "{name}: {rule:?} window viewport at line {}",
                    target + 1
                );
            }
        }
        if std::env::var_os("OV_C641_SHOW").is_some() {
            println!(
                "oracle file={name} lines={lines} captures={} viewports={viewports} \
                 window_rows_unlike_whole_parse={differing}",
                expected.len()
            );
        }
    }
    hit
}

/// The generated module numbers captures and patterns as `Query` does.
#[test]
fn c641_generated_numbering_matches_query() {
    let query = rust_full_query();
    let compiled = Query::new(&rust_language(), &query).expect("query compiles");
    assert_eq!(super::matcher_rust::CAPTURE_NAMES, compiled.capture_names());
    assert_eq!(super::matcher_rust::PATTERN_COUNT, compiled.pattern_count());
}

/// Rows and captures equal the full query's on the quick sources, and the
/// sources exercise every pattern but the unmatchable one.
#[test]
fn c641_generated_matches_query() {
    let assets = Assets::load();
    let theme = assets.theme(None);
    let colouring = super::rust_colouring(theme, true);
    let hit = oracle(&quick_sources(), 41, theme, &colouring);
    let missed: Vec<usize> = (0..super::matcher_rust::PATTERN_COUNT)
        .filter(|pattern| !hit.contains(&(*pattern as u32)))
        .collect();
    let query = rust_full_query();
    let patterns = split_patterns(&query);
    assert_eq!(
        missed,
        NEVER_MATCHED,
        "patterns no source matched: {:#?}",
        missed
            .iter()
            .map(|index| patterns[*index].text)
            .collect::<Vec<_>>()
    );
}

/// Translated regexes decide as the regex crate does, including on
/// non-ASCII text (where the regex is compiled for `\d`).
#[test]
fn c641_regex_translation_matches_regex() {
    let texts = [
        "",
        "A",
        "AB",
        "Ab",
        "MAX_SIZE",
        "MAX_1",
        "M",
        "_A",
        "aB",
        "A'",
        "AÉ",
        "É",
        "A١٢",
        "Ŀ",
        "x::Y",
        "A\n",
        "ks",
        "KS",
        "\u{17f}",
        "\u{212a}s",
    ];
    for pattern in [
        "^[A-Z]",
        "^[A-Z][A-Z\\d_]+$",
        "^[A-Z][A-Z\\d_]+$'",
        "^_*[A-Z][A-Z\\d_]*$",
        "[a-z]+",
        "^(self|super)$",
        "(?i)^ks",
    ] {
        let regex = regex::bytes::Regex::new(pattern).expect("regex compiles");
        let translated = translate_regex(pattern);
        let atoms = match &translated {
            Some((atoms, _)) => atoms.clone(),
            None => continue,
        };
        // Interpret the generated atom list through the runtime.
        let program = parse_atoms(&atoms);
        let re = matcher_runtime::Re {
            pattern: Box::leak(pattern.to_owned().into_boxed_str()),
            atoms: Box::leak(program.into_boxed_slice()),
            ascii_only: translated.as_ref().is_some_and(|(_, ascii)| *ascii),
            translated: true,
            fallback: std::sync::OnceLock::new(),
        };
        for text in texts {
            assert_eq!(
                re.is_match(text.as_bytes()),
                regex.is_match(text.as_bytes()),
                "{pattern:?} on {text:?}"
            );
        }
    }
    assert!(translate_regex("^(self|super)$").is_none());
    let words = regex_words("^(self|super|s)$").expect("a word list");
    let regex = regex::bytes::Regex::new("^(self|super|s)$").expect("regex compiles");
    for text in ["self", "super", "s", "selfx", "xself", "", "Self", "supe"] {
        assert_eq!(
            words.iter().any(|word| word == text),
            regex.is_match(text.as_bytes()),
            "{text:?}"
        );
    }
    assert_eq!(regex_words("^[A-Z]$"), None);
    assert_eq!(regex_words("^(a|b+)$"), None);
    assert!(translate_regex("(?i)^ks").is_some_and(|(_, ascii)| !ascii));
    assert!(translate_regex("^[A-Z]").is_some_and(|(_, ascii)| ascii));
}

/// The runtime atoms the generator wrote as `atoms` source text.
fn parse_atoms(text: &str) -> Vec<matcher_runtime::Atom> {
    let inner = text.trim_start_matches("&[").trim_end_matches(']');
    let mut atoms = Vec::new();
    for part in inner.split("Atom::").filter(|part| !part.trim().is_empty()) {
        let part = part.trim().trim_end_matches(',').trim();
        atoms.push(match part {
            "Start" => matcher_runtime::Atom::Start,
            "End" => matcher_runtime::Atom::End,
            set => {
                let number = |key: &str| -> &str {
                    let from = set.find(key).expect("key") + key.len();
                    set[from..].split([',', ' ', '}']).next().expect("number")
                };
                matcher_runtime::Atom::Set {
                    bits: u128::from_str_radix(number("bits: ").trim_start_matches("0x"), 16)
                        .expect("bits"),
                    min: number("min: ").parse().expect("min"),
                    max: number("max: ").parse().expect("max"),
                }
            }
        });
    }
    atoms
}

/// The oracle over the C631 and C633 files: the three deep-open fixtures
/// (`OV_C641_DIR`, default `~/.cache/org-view/deep-open-timing`) and four
/// repository sources, every 41 lines (`OV_C631_STEP`).
#[test]
#[ignore = "C641 oracle over large files; run in release"]
fn c641_oracle_sweep() {
    let dir = std::env::var("OV_C641_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            PathBuf::from(std::env::var("HOME").expect("HOME"))
                .join(".cache/org-view/deep-open-timing")
        });
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let mut files: Vec<PathBuf> = ["mode.rs", "big.rs", "huge.rs"]
        .iter()
        .map(|name| dir.join(name))
        .collect();
    files.extend(
        [
            "src/tui.rs",
            "src/render.rs",
            "src/tui/faces.rs",
            "src/source_outline.rs",
            "src/xref/locals.rs",
        ]
        .iter()
        .map(|name| repo.join(name)),
    );
    let step = std::env::var("OV_C631_STEP")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(41);
    let mut sources = quick_sources();
    sources.extend(files.iter().map(|path| {
        (
            path.display().to_string(),
            std::fs::read(path).unwrap_or_else(|error| panic!("{}: {error}", path.display())),
        )
    }));
    let assets = Assets::load();
    let theme = assets.theme(None);
    let colouring = super::rust_colouring(theme, true);
    let hit = oracle(&sources, step, theme, &colouring);
    println!(
        "oracle sources={} patterns_hit={}",
        sources.len(),
        hit.len()
    );
}

// ---------------------------------------------------------------------------
// The other grammars: the same steps, interpreted, against their `Query`.
//
// The generated code is checked for Rust only. For the other grammars an
// interpreter applies the same expanded steps and the same matching rules
// (kinds, fields, ordered child steps, predicates) at run time, so a
// difference from `Query` shows where the subset's semantics would be wrong
// for that grammar before any code is generated for it.

/// A resolved text predicate.
type TextTest = Box<dyn Fn(&[u8]) -> bool>;

/// A step with its kind, field and predicates resolved.
struct Resolved {
    kind: Option<u16>,
    named_only: bool,
    field: Option<u16>,
    negated: Vec<u16>,
    children: Vec<Resolved>,
    /// Each text test and whether it must pass (or fail).
    predicates: Vec<(TextTest, bool)>,
}

/// One way a pattern captures a node: the steps from the pattern's root to
/// the captured step, and each step's index among its parent's children.
struct InterpretedRule {
    pattern: u32,
    captures: Vec<u32>,
    path: Vec<Resolved>,
    indices: Vec<usize>,
}

fn resolve(language: &Language, step: &Step) -> Resolved {
    let (kind, named_only) = match &step.kind {
        StepKind::Named(name) => (Some(language.id_for_node_kind(name, true)), false),
        StepKind::Anonymous(name) => (Some(language.id_for_node_kind(name, false)), false),
        StepKind::AnyNamed => (None, true),
        StepKind::Any => (None, false),
    };
    let field = |name: &String| {
        language
            .field_id_for_name(name)
            .unwrap_or_else(|| panic!("field {name}"))
            .get()
    };
    Resolved {
        kind,
        named_only,
        field: step.field.as_ref().map(field),
        negated: step.negated.iter().map(field).collect(),
        children: step
            .children
            .iter()
            .map(|child| resolve(language, child))
            .collect(),
        predicates: step
            .predicates
            .iter()
            .map(|predicate| -> (TextTest, bool) {
                match predicate.clone() {
                    Predicate::Match { regex, positive } => {
                        let regex = regex::bytes::Regex::new(&regex).expect("regex");
                        (Box::new(move |text| regex.is_match(text)), positive)
                    }
                    Predicate::Eq { text, positive } => {
                        (Box::new(move |node| node == text.as_bytes()), positive)
                    }
                    Predicate::AnyOf { texts, positive } => (
                        Box::new(move |node| texts.iter().any(|text| node == text.as_bytes())),
                        positive,
                    ),
                }
            })
            .collect(),
    }
}

fn kind_matches(step: &Resolved, node: Option<tree_sitter::Node<'_>>) -> bool {
    node.is_some_and(|node| match step.kind {
        Some(kind) => node.kind_id() == kind,
        None => !step.named_only || node.is_named(),
    })
}

fn content_matches<'t>(
    walk: &mut matcher_runtime::Walk<'t>,
    step: &Resolved,
    node: tree_sitter::Node<'t>,
    fixed: Option<(usize, tree_sitter::Node<'t>)>,
) -> bool {
    step.negated
        .iter()
        .all(|field| node.child_by_field_id(*field).is_none())
        && step
            .predicates
            .iter()
            .all(|(test, positive)| test(walk.text(node)) == *positive)
        && (step.children.len() == usize::from(fixed.is_some())
            || matcher_runtime::children_match_by(
                walk,
                node,
                step.children.len(),
                fixed,
                &mut |walk, index, kid| {
                    let child = &step.children[index];
                    kind_matches(child, Some(kid.node))
                        && child.field.is_none_or(|field| field == kid.field)
                        && content_matches(walk, child, kid.node, None)
                },
            ))
}

fn rule_matches(walk: &mut matcher_runtime::Walk<'_>, rule: &InterpretedRule) -> bool {
    let depth = rule.path.len() - 1;
    let structure = (1..=depth).all(|up| {
        let child = &rule.path[depth - up + 1];
        child.field.is_none_or(|field| walk.field(up - 1) == field)
            && kind_matches(&rule.path[depth - up], walk.up(up))
    });
    structure
        && content_matches(walk, &rule.path[depth], walk.node(), None)
        && (1..=depth).all(|up| {
            let node = walk.ancestor(up);
            let below = walk.ancestor(up - 1);
            content_matches(
                walk,
                &rule.path[depth - up],
                node,
                Some((rule.indices[depth - up], below)),
            )
        })
}

/// The capture set the interpreted steps of `query` make over `tree`.
fn interpreted_captures(
    language: &Language,
    query: &str,
    tree: &Tree,
    source: &[u8],
) -> CaptureSet {
    let names = capture_names(query);
    let mut rules: Vec<InterpretedRule> = Vec::new();
    for (index, pattern) in parse_query(query).iter().enumerate() {
        assert!(pattern.supported(), "outside the subset: {}", pattern.text);
        for branch in &pattern.branches {
            let mut paths = Vec::new();
            capture_paths(branch, &mut Vec::new(), &mut paths);
            for path in paths {
                let chain: Vec<Resolved> =
                    path.iter().map(|step| resolve(language, step)).collect();
                let indices: Vec<usize> = path
                    .windows(2)
                    .map(|pair| {
                        pair[0]
                            .children
                            .iter()
                            .position(|child| std::ptr::eq(child, pair[1]))
                            .expect("child of its parent")
                    })
                    .collect();
                let step = path[path.len() - 1];
                rules.push(InterpretedRule {
                    pattern: index as u32,
                    captures: step
                        .captures
                        .iter()
                        .map(|capture| {
                            names
                                .iter()
                                .position(|name| name == capture)
                                .expect("named") as u32
                        })
                        .collect(),
                    path: chain,
                    indices,
                });
            }
        }
    }
    let mut set = CaptureSet::new();
    matcher_runtime::run(
        tree.root_node(),
        source,
        0..usize::MAX,
        |walk, emit| {
            let node = walk.node();
            for rule in &rules {
                let step = &rule.path[rule.path.len() - 1];
                if kind_matches(step, Some(node)) && rule_matches(walk, rule) {
                    for capture in &rule.captures {
                        emit(node, rule.pattern, *capture);
                    }
                }
            }
        },
        &mut |node, pattern, capture| {
            set.insert((node.start_byte(), node.end_byte(), pattern, capture));
        },
    );
    set
}

/// Compares the interpreted steps with `Query` on `sources`; returns the
/// number of captures compared and the patterns `Query` matched.
fn interpret_oracle(
    name: &str,
    language: &Language,
    query: &str,
    sources: &[(String, Vec<u8>)],
) -> (usize, BTreeSet<u32>) {
    let compiled = Query::new(language, query).expect("query compiles");
    let mut parser = Parser::new();
    parser.set_language(language).expect("grammar loads");
    let (mut count, mut hit) = (0, BTreeSet::new());
    for (file, source) in sources {
        let tree = parser.parse(source, None).expect("parse");
        let expected = query_captures(&compiled, &tree, source);
        let actual = interpreted_captures(language, query, &tree, source);
        let show = |(start, end, pattern, capture): &(usize, usize, u32, u32)| {
            format!(
                "{start}..{end} {:?} pattern {pattern} @{}",
                String::from_utf8_lossy(&source[*start..*end]),
                compiled.capture_names()[*capture as usize]
            )
        };
        let differences: Vec<String> = expected
            .difference(&actual)
            .map(|c| format!("missing {}", show(c)))
            .chain(
                actual
                    .difference(&expected)
                    .map(|c| format!("extra {}", show(c))),
            )
            .take(20)
            .collect();
        assert!(
            differences.is_empty(),
            "{name} {file}: captures differ:\n{}",
            differences.join("\n")
        );
        count += expected.len();
        hit.extend(expected.iter().map(|capture| capture.2));
    }
    (count, hit)
}

/// The steps the generator reads from the Rust query, interpreted, agree
/// with `Query` on the fixture, and small sources in the grammars whose
/// queries use wildcards and optional steps agree too.
#[test]
fn c641_interpreted_steps_match_query() {
    let rust = rust_full_query();
    interpret_oracle(
        "rust",
        &rust_language(),
        &rust,
        &[("fixture".to_owned(), FIXTURE.as_bytes().to_vec())],
    );
    let queries = super::grammar_queries();
    let query = |wanted: &str| {
        queries
            .iter()
            .find(|(name, _, _)| *name == wanted)
            .map(|(_, language, query)| (language.clone(), query.clone()))
            .expect("grammar listed")
    };
    let cases: [(&str, &str); 3] = [
        (
            "bash",
            "ls -la --all file | grep -v x\necho \"$HOME\" 'a'\n",
        ),
        (
            "json",
            "{\"a\": 1, \"b\": [true, null, \"s\"], \"c\": {\"d\": 2.5}}\n",
        ),
        (
            "sql",
            "SELECT CAST(a AS INT), b FROM t WHERE c = -1.5 AND d = 'x';\n",
        ),
    ];
    for (name, source) in cases {
        let (language, text) = query(name);
        let (count, _) = interpret_oracle(
            name,
            &language,
            &text,
            &[("inline".to_owned(), source.as_bytes().to_vec())],
        );
        assert!(count > 0, "{name}: no captures");
    }
}

/// The interpreted steps against `Query` for every grammar on sample
/// sources: bat's syntax-test sources (`OV_C641_SAMPLES`, default in the
/// cargo registry) and this repository's Python, TOML and JSON files.
#[test]
#[ignore = "C641 survey oracle over sample sources"]
fn c641_interpret_other_grammars() {
    let samples = std::env::var("OV_C641_SAMPLES").map(PathBuf::from).unwrap_or_else(|_| {
        PathBuf::from(std::env::var("HOME").expect("HOME")).join(
            ".cargo/registry/src/index.crates.io-1949cf8c6b5b557f/bat-0.26.1/tests/syntax-tests/source",
        )
    });
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let read = |paths: Vec<PathBuf>| -> Vec<(String, Vec<u8>)> {
        paths
            .into_iter()
            .map(|path| {
                let bytes = std::fs::read(&path)
                    .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
                (path.display().to_string(), bytes)
            })
            .collect()
    };
    let listed = |dir: PathBuf, extension: &str| -> Vec<PathBuf> {
        let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
            .unwrap_or_else(|error| panic!("{}: {error}", dir.display()))
            .map(|entry| entry.expect("entry").path())
            .filter(|path| path.extension().is_some_and(|ext| ext == extension))
            .collect();
        paths.sort();
        paths
    };
    let sources: Vec<(&str, Vec<PathBuf>)> = vec![
        ("c", vec![samples.join("C/test.c")]),
        (
            "bash",
            vec![
                samples.join("Bash/batgrep.sh"),
                samples.join("Bash/simple.sh"),
                repo.join("scripts/deploy.sh"),
            ],
        ),
        ("sql", vec![samples.join("SQL/ims.sql")]),
        ("elisp", vec![samples.join("Lisp/utils.lisp")]),
        ("go", vec![samples.join("Go/main.go")]),
        ("javascript", vec![samples.join("JavaScript/test.js")]),
        ("typescript", vec![samples.join("TypeScript/example.ts")]),
        (
            "json",
            vec![
                samples.join("JSON/test.json"),
                repo.join("notes/codex-task-id-allocations.json"),
            ],
        ),
        ("python", listed(repo.join("scripts"), "py")),
        (
            "toml",
            vec![
                repo.join("Cargo.toml"),
                repo.join("examples/faces/faces.toml"),
            ],
        ),
    ];
    let queries = super::grammar_queries();
    for (name, paths) in sources {
        let (_, language, query) = queries
            .iter()
            .find(|(listed, _, _)| *listed == name)
            .expect("grammar listed");
        let (count, hit) = interpret_oracle(name, language, query, &read(paths));
        let patterns = parse_query(query).len();
        println!(
            "interpreted grammar={name} captures={count} patterns_hit={}/{patterns}",
            hit.len()
        );
    }
}

// ---------------------------------------------------------------------------
// Measurements.

/// Resolves every kind and field the generated module tests against the
/// linked grammar and checks the IDs: the first-use alternative to the
/// freshness test.
fn verify_ids(language: &Language) {
    for (name, named, id) in super::matcher_rust::KIND_IDS {
        assert_eq!(language.id_for_node_kind(name, *named), *id, "{name}");
    }
    for (name, id) in super::matcher_rust::FIELD_IDS {
        assert_eq!(
            language.field_id_for_name(name).map(|id| id.get()),
            Some(*id),
            "{name}"
        );
    }
}

/// One cold first use in a fresh process, chosen by `OV_C641_COLD`, on the
/// viewport at `OV_C631_LINE` of `OV_C631_FILE`, coloured from a growing
/// window parse: `gen-deep-partial` (the generated matcher),
/// `gen-deep-partial-verify` (the same, resolving and checking every ID
/// first), `query-deep-partial` (`Query::new` on the path, as in C631) and
/// `regex` (compiling the Rust query's `#match?` regexes, which the
/// generated matcher avoids).
#[test]
#[ignore = "C641 measurement; one sample per process"]
fn c641_cold() {
    let (_, source, starts, target) = super::fixture();
    let case = std::env::var("OV_C641_COLD").expect("OV_C641_COLD names a case");
    let begin = Instant::now();
    let (assets, assets_time) = time(Assets::load);
    let theme = assets.theme(None);
    let view = target..(target + VIEW_ROWS).min(starts.len());
    let start = Instant::now();
    let mut steps: Vec<(&str, Duration)> = Vec::new();
    let window =
        |parser: &mut Parser| partial(parser, &source, &starts, target, view.end, WindowRule::Grow);
    let rows = match case.as_str() {
        "gen-deep-partial" | "gen-deep-partial-verify" => {
            if case.ends_with("verify") {
                let ((), took) = time(|| verify_ids(&rust_language()));
                steps.push(("verify_ids", took));
            }
            let (generated, took) = time(|| Generated::new(theme));
            steps.push(("styles", took));
            let mut parser = rust_parser();
            let ((tree, base, _), parse) = time(|| window(&mut parser));
            let (rows, took) = time(|| generated.rows(&tree, &source, base, &starts, view.clone()));
            steps.push(("parse", parse));
            steps.push(("highlight", took));
            rows
        }
        "query-deep-partial" => {
            let (colouring, took) = time(|| super::rust_colouring(theme, true));
            steps.push(("query_compile", took));
            let mut parser = rust_parser();
            let mut cursor = QueryCursor::new();
            let ((tree, base, _), parse) = time(|| window(&mut parser));
            let (rows, took) =
                time(|| colouring.rows(&tree, &source, base, &starts, view.clone(), &mut cursor));
            steps.push(("parse", parse));
            steps.push(("highlight", took));
            rows
        }
        "regex" => {
            let ((), took) = time(|| {
                for pattern in ["^[A-Z]", "^[A-Z][A-Z\\d_]+$", "^[A-Z][A-Z\\d_]+$'"] {
                    regex::bytes::Regex::new(pattern).expect("regex compiles");
                }
            });
            steps.push(("regex_compile", took));
            vec![String::new(); view.len()]
        }
        other => panic!("unknown case {other}"),
    };
    let coloured = start.elapsed();
    assert_eq!(rows.len(), view.len());
    let steps: Vec<String> = steps
        .iter()
        .map(|(name, took)| format!("{name}_ms={}", ms(*took)))
        .collect();
    println!(
        "cold case={case} assets_ms={} coloured_after_assets_ms={} total_ms={} {}",
        ms(assets_time),
        ms(coloured),
        ms(begin.elapsed()),
        steps.join(" ")
    );
}

/// Warm costs in one process, generated matcher against `QueryCursor`, on
/// `OV_C631_FILE` at `OV_C631_LINE` (medians of `OV_C631_REPS`): a 30-row
/// viewport and a 128-line chunk over the whole tree, the whole file's
/// rows, the whole file's captures alone (no rows), and a growing window
/// parse with its viewport.
#[test]
#[ignore = "C641 measurement; run in release"]
fn c641_warm() {
    let (path, source, starts, target) = super::fixture();
    let reps = super::reps();
    let lines = starts.len();
    let assets = Assets::load();
    let theme = assets.theme(None);
    let colouring = super::rust_colouring(theme, true);
    let generated = Generated::new(theme);
    let mut parser = rust_parser();
    let mut cursor = QueryCursor::new();
    let tree = parser.parse(&source, None).expect("parse");
    println!(
        "file={} lines={lines} target_line={}",
        path.display(),
        target + 1
    );
    let median = |samples: Vec<Duration>| ms(super::median(samples));
    let chunk = super::super::super::CHUNK;
    let ranges = [
        ("viewport", target..(target + VIEW_ROWS).min(lines)),
        ("chunk", target..(target + chunk).min(lines)),
        ("whole_file", 0..lines),
    ];
    for (name, range) in ranges {
        let (mut query, mut generated_times) = (Vec::new(), Vec::new());
        for _ in 0..reps {
            query.push(
                time(|| colouring.rows(&tree, &source, 0, &starts, range.clone(), &mut cursor)).1,
            );
            generated_times
                .push(time(|| generated.rows(&tree, &source, 0, &starts, range.clone())).1);
        }
        println!(
            "warm.{name} query_ms={} generated_ms={}",
            median(query),
            median(generated_times)
        );
    }
    let (mut query, mut generated_times) = (Vec::new(), Vec::new());
    let mut counts = (0, 0);
    for _ in 0..reps.min(5) {
        query.push(
            time(|| {
                let mut captures = cursor.captures(&colouring.query, tree.root_node(), &source[..]);
                let mut count = 0usize;
                while captures.next().is_some() {
                    count += 1;
                }
                counts.0 = count;
            })
            .1,
        );
        generated_times.push(
            time(|| {
                let mut count = 0usize;
                matcher_runtime::run(
                    tree.root_node(),
                    &source,
                    0..usize::MAX,
                    super::matcher_rust::visit,
                    &mut |_, _, _| count += 1,
                );
                counts.1 = count;
            })
            .1,
        );
    }
    println!(
        "warm.captures_only query_ms={} generated_ms={} query_captures={} generated_captures={}",
        median(query),
        median(generated_times),
        counts.0,
        counts.1
    );
    let view = target..(target + VIEW_ROWS).min(lines);
    let (mut query, mut generated_times) = (Vec::new(), Vec::new());
    for _ in 0..reps {
        query.push(
            time(|| {
                let (tree, base, _) = partial(
                    &mut parser,
                    &source,
                    &starts,
                    target,
                    view.end,
                    WindowRule::Grow,
                );
                colouring.rows(&tree, &source, base, &starts, view.clone(), &mut cursor)
            })
            .1,
        );
        generated_times.push(
            time(|| {
                let (tree, base, _) = partial(
                    &mut parser,
                    &source,
                    &starts,
                    target,
                    view.end,
                    WindowRule::Grow,
                );
                generated.rows(&tree, &source, base, &starts, view.clone())
            })
            .1,
        );
    }
    println!(
        "warm.partial_viewport query_ms={} generated_ms={}",
        median(query),
        median(generated_times)
    );
}
