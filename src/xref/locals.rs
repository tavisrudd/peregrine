//! `xref-locals`: the binding a name at point refers to within its own
//! buffer, resolved by scope over a tree-sitter parse.
//!
//! A mode supplies a [`LocalsGrammar`] beside its outline grammar: a locals
//! query in the tree-sitter convention and a few facts about which nodes
//! bind names. The resolver here is written once: it walks from point's
//! innermost scope outward and takes the nearest visible binding, so an
//! inner binding shadows an outer one. A name it cannot resolve, such as one
//! imported or defined in another file, passes to the next backend.
//!
//! Capture names the queries use:
//! - `@local.scope`: a node whose extent bounds the bindings made in it.
//! - `@local.scope.shallow`: a scope whose bindings only code directly in
//!   it sees, not code in scopes nested inside it (a Python class body).
//! - `@local.definition`: a binding in the innermost scope around it. The
//!   node is a name, or a pattern whose binding names are collected.
//! - `@local.definition.hoisted`: a binding visible throughout its scope,
//!   before it as well as after (an item, a module-level name).
//! - `@local.definition.outer`: a hoisted binding of the scope around the
//!   innermost one, such as a function's name, which its callers see while
//!   its parameters stay inside it.
//! - `@local.declaration`: in the same match as a definition, the node
//!   after whose end the binding is visible, so that `let x = x + 1` reads
//!   the outer `x` on its right-hand side.

use super::{Answer, Location, XrefBackend, XrefQuery};
use crate::command_name::Name;
use crate::mode::MajorMode;
use crate::worker::WorkerPermit;
use std::{ops::ControlFlow, sync::OnceLock};
use tree_sitter::{
    Language, Node, ParseOptions, Parser, Query, QueryCursor, StreamingIterator, Tree, TreeCursor,
};

/// A buffer larger than this is not parsed for locals: a syntax tree costs
/// tens of times the text it covers.
const SOURCE_LIMIT: usize = 2 << 20;

/// How many query matches pass between cancellation checks.
const MATCHES_PER_CHECK: usize = 256;

/// `(parent kind, field)` positions; the field `*` covers every child.
pub(crate) type Positions = &'static [(&'static str, &'static str)];

/// What a mode tells the locals resolver about its language. The grammar
/// itself is the mode's outline grammar.
pub(crate) struct LocalsGrammar {
    /// The locals query, in the capture convention described above.
    query: &'static str,
    /// Node kinds that are a bound name inside a definition pattern, and
    /// that a reference resolved by scope has, such as `identifier`.
    binding_kinds: &'static [&'static str],
    /// Positions inside a definition pattern that bind nothing: a struct
    /// pattern's type, a default value, a match guard, an attribute's
    /// object.
    pattern_skips: Positions,
    /// Positions where a name is not resolved by scope: a field or
    /// attribute name, a path segment, a keyword argument's name.
    unscoped: Positions,
    compiled: OnceLock<Option<Query>>,
}

fn covers(positions: Positions, parent: Node<'_>, field: Option<&str>) -> bool {
    positions.iter().any(|(kind, excluded)| {
        *kind == parent.kind() && (*excluded == "*" || Some(*excluded) == field)
    })
}

impl LocalsGrammar {
    pub(crate) const fn new(
        query: &'static str,
        binding_kinds: &'static [&'static str],
        pattern_skips: Positions,
        unscoped: Positions,
    ) -> Self {
        Self {
            query,
            binding_kinds,
            pattern_skips,
            unscoped,
            compiled: OnceLock::new(),
        }
    }

    /// The query compiled for `language`, built once per process; `None`
    /// when it does not compile, which a test rules out for every mode.
    fn compiled(&self, language: &Language) -> Option<&Query> {
        self.compiled
            .get_or_init(|| Query::new(language, self.query).ok())
            .as_ref()
    }

    fn binds(&self, node: Node<'_>) -> bool {
        self.binding_kinds.contains(&node.kind())
    }

    /// Whether `node` sits where a name means a binding or a reference
    /// resolved by scope, rather than a field, a type or a path segment.
    fn scoped_name(&self, node: Node<'_>) -> bool {
        if !self.binds(node) {
            return false;
        }
        let Some(parent) = node.parent() else {
            return true;
        };
        let mut cursor = parent.walk();
        let mut field = None;
        if cursor.goto_first_child() {
            loop {
                if cursor.node().id() == node.id() {
                    field = cursor.field_name();
                    break;
                }
                if !cursor.goto_next_sibling() {
                    break;
                }
            }
        }
        !covers(self.unscoped, parent, field)
    }
}

/// The `core/xref-locals` backend.
pub(crate) struct Locals;

impl XrefBackend for Locals {
    fn name(&self) -> Name {
        Name::core("xref-locals")
    }

    fn applies(&self, mode: &'static MajorMode) -> bool {
        mode.locals().is_some()
    }

    fn definitions(&self, query: &XrefQuery, permit: &WorkerPermit) -> Result<Answer, String> {
        let (Some((grammar, language)), Some(source), Some(point)) =
            (query.mode.locals(), query.source.as_deref(), query.point)
        else {
            return Ok(Answer::Pass);
        };
        Ok(
            match resolve(
                grammar,
                &language,
                query.mode.parses_in_pieces(),
                source,
                point,
                &query.identifier,
                permit,
            )? {
                Some(byte) => Answer::Found(vec![location(query, source, byte)]),
                None => Answer::Pass,
            },
        )
    }

    fn references(&self, query: &XrefQuery, permit: &WorkerPermit) -> Result<Answer, String> {
        let (Some((grammar, language)), Some(source), Some(point)) =
            (query.mode.locals(), query.source.as_deref(), query.point)
        else {
            return Ok(Answer::Pass);
        };
        Ok(
            match references(
                grammar,
                &language,
                query.mode.parses_in_pieces(),
                source,
                point,
                &query.identifier,
                permit,
            )? {
                Some(uses) if !uses.is_empty() => Answer::Found(
                    uses.into_iter()
                        .map(|byte| location(query, source, byte))
                        .collect(),
                ),
                _ => Answer::Pass,
            },
        )
    }
}

/// The location of the definition starting at `byte` of the origin buffer.
fn location(query: &XrefQuery, source: &[u8], byte: usize) -> Location {
    super::source_location(&query.origin, source, byte)
}

/// How a binding is seen in its scope.
#[derive(Clone, Copy, Eq, PartialEq)]
enum Reach {
    /// From the end of its declaration on.
    Ordered,
    /// Throughout its scope.
    Hoisted,
    /// Throughout the scope around its innermost one.
    Outer,
}

/// One binding of the wanted name.
struct Definition {
    start: usize,
    /// Where code begins to see an ordered binding.
    visible_from: usize,
    hoisted: bool,
    /// The scope the binding belongs to.
    scope: Scope,
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct Scope {
    start: usize,
    end: usize,
    shallow: bool,
}

impl Scope {
    fn contains(self, byte: usize) -> bool {
        self.start <= byte && byte < self.end
    }

    fn size(self) -> usize {
        self.end - self.start
    }
}

/// A buffer at least this large is parsed only where its text can matter;
/// a smaller one is parsed whole.
const PARTIAL_PARSE_MIN: usize = 64 << 10;

/// What a pass over a parse found for the reference.
enum Outcome {
    /// The name at point is a field, path segment or other name that scope
    /// does not resolve, or a hoisted binding itself: pass.
    Pass,
    /// A binding visible from point, and whether it is a file-level one.
    Found {
        start: usize,
        file_level: bool,
    },
    NotFound,
}

/// The start byte of the binding of `name` that point at byte `point` of
/// `source` sees, or `None` when the buffer does not bind it there, or when
/// point is on a hoisted binding itself, whose other definitions the
/// project search lists.
///
/// A large buffer whose mode parses in pieces is parsed only where its text
/// can matter. First the top-level item holding point, which holds every
/// scope around it below file level: a binding found there below file level
/// is the answer. Otherwise the items whose text contains the name, which
/// hold every file-level binding of it; bindings in other items' inner
/// scopes are invisible from point. When those items cover most of the
/// buffer, or a part does not parse cleanly alone, the whole buffer is
/// parsed.
fn resolve(
    grammar: &LocalsGrammar,
    language: &Language,
    pieces: bool,
    source: &[u8],
    point: usize,
    name: &str,
    permit: &WorkerPermit,
) -> Result<Option<usize>, String> {
    if source.len() > SOURCE_LIMIT || name.is_empty() || point > source.len() {
        return Ok(None);
    }
    let Some(query) = grammar.compiled(language) else {
        return Ok(None);
    };
    let mut parser = Parser::new();
    if parser.set_language(language).is_err() {
        return Ok(None);
    }
    let partial = pieces && source.len() >= PARTIAL_PARSE_MIN;
    let mut parse_clean =
        |ranges: &[std::ops::Range<usize>]| -> Result<Option<Tree>, String> {
            Ok(parse(&mut parser, source, ranges, permit)?
                .filter(|tree| !tree.root_node().has_error()))
        };
    if partial {
        let around = crate::source_outline::item_around(source, point);
        // An item covering much of the file saves little over the parse
        // that follows when it holds no local binding.
        if around.len() <= source.len() / 4 {
            if let Some(tree) = parse_clean(&[around])? {
                match analyse(grammar, query, &tree, source, point, name, permit)? {
                    Outcome::Pass => return Ok(None),
                    Outcome::Found {
                        start,
                        file_level: false,
                    } => return Ok(Some(start)),
                    Outcome::Found { .. } | Outcome::NotFound => {}
                }
            }
        }
    }
    let mut tree = None;
    if partial {
        if let Some(items) = relevant_items(source, point, name) {
            tree = parse_clean(&items)?;
        }
    }
    let tree = match tree {
        Some(tree) => tree,
        None => match parse(&mut parser, source, &[], permit)? {
            Some(tree) => tree,
            None => return Ok(None),
        },
    };
    Ok(
        match analyse(grammar, query, &tree, source, point, name, permit)? {
            Outcome::Found { start, .. } => Some(start),
            Outcome::Pass | Outcome::NotFound => None,
        },
    )
}

/// The top-level items of `source` that can bind `name` for point: the one
/// holding `point` and every one whose text contains `name`, in order and
/// merged; `None` when they cover more than half the buffer.
fn relevant_items(source: &[u8], point: usize, name: &str) -> Option<Vec<std::ops::Range<usize>>> {
    let around = crate::source_outline::item_around(source, point);
    let mut items = vec![around.clone()];
    let mut covered = around.len();
    for found in memchr::memmem::find_iter(source, name.as_bytes()) {
        if around.contains(&found) || items.last().is_some_and(|item| item.contains(&found)) {
            continue;
        }
        let item = crate::source_outline::item_around(source, found);
        covered += item.len();
        if covered > source.len() / 2 {
            return None;
        }
        items.push(item);
    }
    items.sort_by_key(|item| item.start);
    let mut merged: Vec<std::ops::Range<usize>> = Vec::with_capacity(items.len());
    for item in items {
        match merged.last_mut() {
            Some(last) if item.start <= last.end => last.end = last.end.max(item.end),
            _ => merged.push(item),
        }
    }
    Some(merged)
}

/// Parses `source`, or only its bytes in `ranges` (keeping their offsets)
/// when there are any, stopping early if the job is cancelled.
fn parse(
    parser: &mut Parser,
    source: &[u8],
    ranges: &[std::ops::Range<usize>],
    permit: &WorkerPermit,
) -> Result<Option<Tree>, String> {
    let ranges: Vec<_> = ranges
        .iter()
        .map(|range| tree_sitter::Range {
            start_byte: range.start,
            end_byte: range.end,
            start_point: point_at(source, range.start),
            end_point: point_at(source, range.end),
        })
        .collect();
    if parser.set_included_ranges(&ranges).is_err() {
        return Ok(None);
    }
    let mut cancelled = |_: &tree_sitter::ParseState| {
        if permit.cancelled() {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    };
    let tree = parser.parse_with_options(
        &mut |at, _| source.get(at..).unwrap_or_default(),
        None,
        Some(ParseOptions::new().progress_callback(&mut cancelled)),
    );
    permit.check()?;
    Ok(tree)
}

/// The row and byte column of byte `at`.
fn point_at(source: &[u8], at: usize) -> tree_sitter::Point {
    let before = &source[..at];
    let line_start = before
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |newline| newline + 1);
    tree_sitter::Point {
        row: before.iter().filter(|byte| **byte == b'\n').count(),
        column: at - line_start,
    }
}

/// The reference at `point` in `tree`: the start of the name node there, or
/// `point` itself when point is not on one; `None` when the name there is
/// a field, path segment or other name that scope does not resolve.
fn reference_at(
    grammar: &LocalsGrammar,
    tree: &Tree,
    source: &[u8],
    point: usize,
    name: &str,
) -> Option<usize> {
    let root = tree.root_node();
    let at_point = [point, point.saturating_sub(1)].into_iter().find_map(|at| {
        root.named_descendant_for_byte_range(at, at)
            .filter(|node| node.utf8_text(source).ok() == Some(name))
    });
    match at_point {
        Some(node) if !grammar.scoped_name(node) => None,
        Some(node) => Some(node.start_byte()),
        None => Some(point),
    }
}

/// Every scope in a parse and every binding of one name, ready to resolve
/// references to it.
struct Bindings {
    /// Innermost first: a smaller scope nests inside a larger one.
    scopes: Vec<Scope>,
    definitions: Vec<Definition>,
    /// The parse's root extent: a binding of that scope is file-level.
    root: (usize, usize),
}

impl Bindings {
    fn collect(
        grammar: &LocalsGrammar,
        query: &Query,
        tree: &Tree,
        source: &[u8],
        name: &str,
        permit: &WorkerPermit,
    ) -> Result<Self, String> {
        let root = tree.root_node();
        let mut scopes = Vec::new();
        let mut bindings = Vec::new();
        let names = query.capture_names();
        let mut cursor = QueryCursor::new();
        let mut matches = cursor.matches(query, root, source);
        let mut seen = 0;
        while let Some(found) = matches.next() {
            seen += 1;
            if seen % MATCHES_PER_CHECK == 0 {
                permit.check()?;
            }
            let declared = found
                .captures
                .iter()
                .find(|capture| names[capture.index as usize] == "local.declaration")
                .map(|capture| capture.node.end_byte());
            for capture in found.captures {
                let node = capture.node;
                let reach = match names[capture.index as usize] {
                    kind @ ("local.scope" | "local.scope.shallow") => {
                        scopes.push(Scope {
                            start: node.start_byte(),
                            end: node.end_byte(),
                            shallow: kind == "local.scope.shallow",
                        });
                        continue;
                    }
                    "local.definition" => Reach::Ordered,
                    "local.definition.hoisted" => Reach::Hoisted,
                    "local.definition.outer" => Reach::Outer,
                    _ => continue,
                };
                collect(grammar, node, source, name, &mut |start| {
                    bindings.push((start, declared.unwrap_or(start), reach))
                });
            }
        }
        permit.check()?;
        scopes.sort_by_key(|scope| (scope.size(), scope.start));
        scopes.dedup_by_key(|scope| (scope.start, scope.end));
        let mut collected = Self {
            scopes,
            definitions: Vec::new(),
            root: (root.start_byte(), root.end_byte()),
        };
        collected.definitions = bindings
            .into_iter()
            .filter_map(|(start, visible_from, reach)| {
                let scope = collected.innermost(start, None)?;
                let scope = match reach {
                    Reach::Outer => collected.innermost(start, Some(scope))?,
                    Reach::Ordered | Reach::Hoisted => scope,
                };
                Some(Definition {
                    start,
                    visible_from,
                    hoisted: reach != Reach::Ordered,
                    scope,
                })
            })
            .collect();
        Ok(collected)
    }

    /// The innermost scope holding `byte`, strictly around `outside` when
    /// given.
    fn innermost(&self, byte: usize, outside: Option<Scope>) -> Option<Scope> {
        self.scopes.iter().copied().find(|scope| {
            scope.contains(byte)
                && outside.is_none_or(|inner| {
                    scope.start <= inner.start && inner.end <= scope.end && *scope != inner
                })
        })
    }

    /// Whether `reference` is a hoisted binding itself, whose other
    /// definitions the project search lists.
    fn hoisted_at(&self, reference: usize) -> bool {
        self.definitions
            .iter()
            .any(|definition| definition.hoisted && definition.start == reference)
    }

    /// The binding the reference at `reference` sees.
    fn resolve(&self, reference: usize) -> Option<&Definition> {
        let reference_scope = self.innermost(reference, None);
        let visible = |definition: &&Definition| {
            definition.scope.contains(reference)
                && (!definition.scope.shallow || reference_scope == Some(definition.scope))
        };
        let depth = |definition: &Definition| definition.scope.size();
        // An ordered binding made before the reference in the innermost
        // scope wins; failing that, a hoisted binding anywhere in the scope.
        let before = self
            .definitions
            .iter()
            .filter(visible)
            .filter(|definition| {
                definition.start == reference || definition.visible_from <= reference
            })
            .min_by_key(|definition| (depth(definition), usize::MAX - definition.start));
        before.or_else(|| {
            self.definitions
                .iter()
                .filter(visible)
                .filter(|definition| definition.hoisted)
                .min_by_key(|definition| (depth(definition), definition.start))
        })
    }

    fn file_level(&self, definition: &Definition) -> bool {
        (definition.scope.start, definition.scope.end) == self.root
    }
}

/// Resolves the reference at `point` in `tree`.
fn analyse(
    grammar: &LocalsGrammar,
    query: &Query,
    tree: &Tree,
    source: &[u8],
    point: usize,
    name: &str,
    permit: &WorkerPermit,
) -> Result<Outcome, String> {
    let Some(reference) = reference_at(grammar, tree, source, point, name) else {
        return Ok(Outcome::Pass);
    };
    let bindings = Bindings::collect(grammar, query, tree, source, name, permit)?;
    if bindings.hoisted_at(reference) {
        return Ok(Outcome::Pass);
    }
    Ok(match bindings.resolve(reference) {
        Some(definition) => Outcome::Found {
            start: definition.start,
            file_level: bindings.file_level(definition),
        },
        None => Outcome::NotFound,
    })
}

/// The start bytes of every use of the local binding the name at `point`
/// refers to, its binding included, in order; `None` when the name there is
/// not a local binding below file level, whose uses another backend lists.
fn references(
    grammar: &LocalsGrammar,
    language: &Language,
    pieces: bool,
    source: &[u8],
    point: usize,
    name: &str,
    permit: &WorkerPermit,
) -> Result<Option<Vec<usize>>, String> {
    if source.len() > SOURCE_LIMIT || name.is_empty() || point > source.len() {
        return Ok(None);
    }
    let Some(query) = grammar.compiled(language) else {
        return Ok(None);
    };
    let mut parser = Parser::new();
    if parser.set_language(language).is_err() {
        return Ok(None);
    }
    // A local binding and all its uses lie inside the top-level item that
    // holds point, so a large buffer parses only that item.
    let mut tree = None;
    if pieces && source.len() >= PARTIAL_PARSE_MIN {
        let around = crate::source_outline::item_around(source, point);
        if around.len() <= source.len() / 4 {
            tree = parse(&mut parser, source, &[around], permit)?
                .filter(|tree| !tree.root_node().has_error());
        }
    }
    let tree = match tree {
        Some(tree) => tree,
        None => match parse(&mut parser, source, &[], permit)? {
            Some(tree) => tree,
            None => return Ok(None),
        },
    };
    let Some(reference) = reference_at(grammar, &tree, source, point, name) else {
        return Ok(None);
    };
    let bindings = Bindings::collect(grammar, query, &tree, source, name, permit)?;
    if bindings.hoisted_at(reference) {
        return Ok(None);
    }
    let Some(target) = bindings.resolve(reference) else {
        return Ok(None);
    };
    if bindings.file_level(target) {
        return Ok(None);
    }
    let (target_start, scope) = (target.start, target.scope);
    // Every name node in the binding's scope that resolves to it.
    let mut uses = Vec::new();
    let mut stack = vec![tree.root_node()];
    while let Some(node) = stack.pop() {
        if node.end_byte() <= scope.start || node.start_byte() >= scope.end {
            continue;
        }
        if grammar.binds(node) {
            if node.utf8_text(source).ok() == Some(name)
                && grammar.scoped_name(node)
                && bindings.resolve(node.start_byte()).map(|found| found.start)
                    == Some(target_start)
            {
                uses.push(node.start_byte());
            }
            continue;
        }
        let mut cursor = node.walk();
        stack.extend(node.named_children(&mut cursor));
    }
    uses.sort_unstable();
    uses.dedup();
    Ok(Some(uses))
}

/// Report the start of each binding of `name` in the definition capture
/// `node`: the node itself when it is a name, else the names its pattern
/// binds.
fn collect(
    grammar: &LocalsGrammar,
    node: Node<'_>,
    source: &[u8],
    name: &str,
    found: &mut impl FnMut(usize),
) {
    if grammar.binds(node) {
        if node.utf8_text(source).ok() == Some(name) {
            found(node.start_byte());
        }
        return;
    }
    let mut cursor = node.walk();
    walk_pattern(grammar, &mut cursor, source, name, found);
}

fn walk_pattern(
    grammar: &LocalsGrammar,
    cursor: &mut TreeCursor<'_>,
    source: &[u8],
    name: &str,
    found: &mut impl FnMut(usize),
) {
    let parent = cursor.node();
    if !cursor.goto_first_child() {
        return;
    }
    loop {
        let node = cursor.node();
        if node.is_named() && !covers(grammar.pattern_skips, parent, cursor.field_name()) {
            if grammar.binds(node) {
                if node.utf8_text(source).ok() == Some(name) {
                    found(node.start_byte());
                }
            } else {
                walk_pattern(grammar, cursor, source, name, found);
            }
        }
        if !cursor.goto_next_sibling() {
            break;
        }
    }
    cursor.goto_parent();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mode::{
        BASH_MODE, C_MODE, EMACS_LISP_MODE, GO_MODE, JS_MODE, LEAN_MODE, NUSHELL_MODE, PYTHON_MODE,
        RUST_MODE, TSX_MODE, TYPESCRIPT_MODE,
    };

    /// The 1-based line `name`'s reference resolves to, with point at the
    /// start of the `nth` occurrence of `at` in `source` plus `offset`.
    fn resolved(
        mode: &'static MajorMode,
        source: &str,
        at: &str,
        nth: usize,
        name: &str,
    ) -> Option<usize> {
        let point = source
            .match_indices(at)
            .nth(nth)
            .unwrap_or_else(|| panic!("no occurrence {nth} of {at:?}"))
            .0
            + at.find(name).unwrap_or(0);
        let (grammar, language) = mode.locals().unwrap();
        let pieces = mode.parses_in_pieces();
        let line = |text: &str| {
            resolve(
                grammar,
                &language,
                pieces,
                text.as_bytes(),
                point,
                name,
                &WorkerPermit::for_test(),
            )
            .unwrap()
            .map(|byte| 1 + text[..byte].matches('\n').count())
        };
        let whole = line(source);
        if pieces {
            // The same lookup with the buffer padded past the partial
            // parse's threshold must give the same answer.
            let filler = match mode.label {
                "Rust" => "\nfn filler() {}\n",
                "Python" => "\ndef filler():\n    pass\n",
                "Go" => "\nfunc filler() {}\n",
                _ => "\nfunction filler() {}\n",
            };
            let mut padded = source.to_owned();
            while padded.len() < PARTIAL_PARSE_MIN {
                padded.push_str(filler);
            }
            assert_eq!(
                line(&padded),
                whole,
                "partial parse differs for {name:?} at {at:?}"
            );
        }
        whole
    }

    /// Times resolutions in a large Rust file, splitting out the parse.
    /// `OV_LOCALS_FILE` names the file (default `src/tui.rs`),
    /// `OV_LOCALS_AT` a unique text whose first word is the name looked up
    /// (default: `runtime` near the file's end), `OV_LOCALS_ROUNDS` the
    /// rounds. The live file is for exploratory runs; comparisons use
    /// the frozen-repository recipe in `docs/context/measurement.org`.
    /// Run with `scripts/guarded-cargo test --profile profiling locals_cost
    /// -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn locals_cost() {
        let var = |name: &str| std::env::var(name).ok();
        let path = var("OV_LOCALS_FILE").unwrap_or_else(|| "src/tui.rs".into());
        let rounds: usize = var("OV_LOCALS_ROUNDS").map_or(3, |rounds| rounds.parse().unwrap());
        let source = std::fs::read(&path).unwrap();
        let text = String::from_utf8_lossy(&source);
        let (point, name) = match var("OV_LOCALS_AT") {
            Some(at) => {
                let point = text.find(&at).expect("OV_LOCALS_AT not found");
                let name: String = at
                    .chars()
                    .take_while(|ch| RUST_MODE.symbol_char(*ch))
                    .collect();
                (point, name)
            }
            None => (source.len().saturating_sub(10), "runtime".to_owned()),
        };
        let (grammar, language) = RUST_MODE.locals().unwrap();
        for _ in 0..rounds {
            // Resolve first: freeing the timing parse's tree just before
            // would charge glibc's heap consolidation to the next allocation.
            let started = std::time::Instant::now();
            let found = resolve(
                grammar,
                &language,
                RUST_MODE.parses_in_pieces(),
                &source,
                point,
                &name,
                &WorkerPermit::for_test(),
            );
            let resolved = started.elapsed();
            let started = std::time::Instant::now();
            let mut parser = Parser::new();
            parser.set_language(&language).unwrap();
            let tree = parser.parse(&source, None).unwrap();
            let parse = started.elapsed();
            drop(tree);
            println!(
                "{path}: {} bytes, parse {parse:?}, resolve {resolved:?}, {name} -> {found:?}",
                source.len(),
            );
        }
    }

    #[test]
    fn a_large_buffer_parses_only_the_items_that_can_bind_the_name() {
        let mut source = String::from("fn first() {}\n\nconst LIMIT: u32 = 3;\n");
        while source.len() < PARTIAL_PARSE_MIN {
            source.push_str("\nfn filler() {}\n");
        }
        source.push_str("\nfn user(count: u32) -> u32 {\n    count + LIMIT\n}\n");
        let bytes = source.as_bytes();
        let point = source.find("count + LIMIT").unwrap();
        let items = relevant_items(bytes, point, "LIMIT").unwrap();
        let texts: Vec<_> = items
            .iter()
            .map(|item| source[item.clone()].trim())
            .collect();
        assert_eq!(
            texts,
            [
                "const LIMIT: u32 = 3;",
                "fn user(count: u32) -> u32 {\n    count + LIMIT\n}"
            ]
        );
        let language = RUST_MODE.locals().unwrap().1;
        let mut parser = Parser::new();
        parser.set_language(&language).unwrap();
        let permit = WorkerPermit::for_test();
        let tree = parse(&mut parser, bytes, &items, &permit).unwrap().unwrap();
        assert!(!tree.root_node().has_error());
        // A name that occurs everywhere covers too much to parse in part.
        assert!(relevant_items(bytes, point, "fn").is_none());
    }

    #[test]
    fn every_locals_query_compiles_against_its_grammar() {
        for mode in [
            &RUST_MODE,
            &PYTHON_MODE,
            &JS_MODE,
            &TYPESCRIPT_MODE,
            &TSX_MODE,
            &GO_MODE,
            &EMACS_LISP_MODE,
            &C_MODE,
            &BASH_MODE,
            &NUSHELL_MODE,
            &LEAN_MODE,
        ] {
            let (grammar, language) = mode.locals().unwrap();
            if let Err(error) = Query::new(&language, grammar.query) {
                panic!("{}: {error}", mode.label);
            }
        }
    }

    #[test]
    fn rust_bindings_resolve_by_scope_and_shadowing() {
        let source = "\
fn helper(count: usize) -> usize {
    let total = count;
    let (left, mut right) = (1, 2);
    if let Some(found) = option {
        use_it(found, left, right);
    }
    let total = total + 1;
    let add = |step: usize, other| step + total + other;
    for item in items {
        match item {
            Kind::Pair { first, second: renamed } => first + renamed,
            Some(inner) => inner,
        }
    }
    {
        let count = 3;
        count
    }
    count + helper(total)
}
";
        let rust = &RUST_MODE;
        assert_eq!(resolved(rust, source, "total = count", 0, "count"), Some(1));
        assert_eq!(resolved(rust, source, "use_it(found", 0, "found"), Some(4));
        assert_eq!(resolved(rust, source, "found, left", 0, "left"), Some(3));
        assert_eq!(resolved(rust, source, "left, right)", 0, "right"), Some(3));
        // The later `let total` shadows the first for code after it.
        assert_eq!(resolved(rust, source, "step + total", 0, "total"), Some(7));
        assert_eq!(resolved(rust, source, "step + total", 0, "step"), Some(8));
        assert_eq!(resolved(rust, source, "+ other;", 0, "other"), Some(8));
        assert_eq!(resolved(rust, source, "match item", 0, "item"), Some(9));
        assert_eq!(
            resolved(rust, source, "first + renamed", 0, "first"),
            Some(11)
        );
        assert_eq!(resolved(rust, source, "+ renamed", 0, "renamed"), Some(11));
        assert_eq!(resolved(rust, source, "=> inner", 0, "inner"), Some(12));
        // The block's own `count` shadows the parameter inside it only.
        assert_eq!(
            resolved(rust, source, "        count\n", 0, "count"),
            Some(16)
        );
        assert_eq!(
            resolved(rust, source, "count + helper", 0, "count"),
            Some(1)
        );
        // A function in the file is visible to its callers.
        assert_eq!(
            resolved(rust, source, "helper(total)", 0, "helper"),
            Some(1)
        );
        // A shadowing `let` reads the outer binding on its right-hand side,
        // and point on a binding resolves to the binding itself.
        assert_eq!(resolved(rust, source, "total + 1", 0, "total"), Some(2));
        assert_eq!(
            resolved(rust, source, "let total = total", 0, "total"),
            Some(7)
        );
    }

    #[test]
    fn rust_fields_paths_types_and_outside_names_pass() {
        let source = "\
fn run(value: Item) {
    let len = value.len;
    Kind::len(value);
    imported(value);
    let Some(x) = make() else { return };
}
";
        let rust = &RUST_MODE;
        // A field shares a local's name but is not a scoped reference.
        assert_eq!(resolved(rust, source, "value.len", 0, "len"), None);
        assert_eq!(resolved(rust, source, "Kind::len", 0, "len"), None);
        assert_eq!(resolved(rust, source, "imported(", 0, "imported"), None);
        // The variant name in a pattern binds nothing.
        assert_eq!(resolved(rust, source, "Some(x)", 0, "Some"), None);
        assert_eq!(resolved(rust, source, "let len", 0, "len"), Some(2));
    }

    #[test]
    fn python_bindings_resolve_by_scope() {
        let source = "\
import os

def outer(path, *rest, flag=os.sep, **options):
    total = 0
    for index, item in enumerate(rest):
        total += item
    squares = [n * n for n in rest]
    with open(path) as handle:
        data = handle.read()
    def inner(total):
        return total + data
    self.value = total
    return inner(total), options, flag, os
";
        let python = &PYTHON_MODE;
        assert_eq!(resolved(python, source, "open(path)", 0, "path"), Some(3));
        assert_eq!(
            resolved(python, source, "enumerate(rest)", 0, "rest"),
            Some(3)
        );
        assert_eq!(resolved(python, source, "+= item", 0, "item"), Some(5));
        assert_eq!(resolved(python, source, "n * n", 0, "n"), Some(7));
        assert_eq!(
            resolved(python, source, "handle.read", 0, "handle"),
            Some(8)
        );
        assert_eq!(
            resolved(python, source, "total + data", 0, "total"),
            Some(10)
        );
        assert_eq!(resolved(python, source, "+ data", 0, "data"), Some(9));
        assert_eq!(
            resolved(python, source, "inner(total), options", 0, "total"),
            Some(4)
        );
        assert_eq!(
            resolved(python, source, "inner(total), options", 0, "inner"),
            Some(10)
        );
        assert_eq!(
            resolved(python, source, "options, flag", 0, "options"),
            Some(3)
        );
        assert_eq!(resolved(python, source, "flag, os", 0, "flag"), Some(3));
        // Attributes and imported names are for other backends.
        assert_eq!(resolved(python, source, "self.value", 0, "value"), None);
        assert_eq!(resolved(python, source, "flag, os", 0, "os"), None);
    }

    #[test]
    fn script_bindings_resolve_by_scope() {
        let source = "\
function make(first, { second, third: renamed }, [fourth], fifth = first) {
  const { sixth } = load();
  for (const item of list) {
    use(item, first, second, renamed, fourth, fifth, sixth);
  }
  const arrow = value => value + helper(first);
  try { risky(); } catch (error) { report(error); }
  return obj.first;
}
function helper(first) { return first; }
";
        for grammar in [&JS_MODE, &TYPESCRIPT_MODE, &TSX_MODE] {
            let at = |name| resolved(grammar, source, "use(item", 0, name);
            assert_eq!(at("item"), Some(3));
            assert_eq!(
                resolved(grammar, source, "first, second", 0, "first"),
                Some(1)
            );
            assert_eq!(
                resolved(grammar, source, "second, renamed", 0, "second"),
                Some(1)
            );
            assert_eq!(
                resolved(grammar, source, "renamed, fourth", 0, "renamed"),
                Some(1)
            );
            assert_eq!(
                resolved(grammar, source, "fourth, fifth", 0, "fourth"),
                Some(1)
            );
            assert_eq!(
                resolved(grammar, source, "fifth, sixth", 0, "fifth"),
                Some(1)
            );
            assert_eq!(resolved(grammar, source, "sixth);", 0, "sixth"), Some(2));
            assert_eq!(
                resolved(grammar, source, "value + helper", 0, "value"),
                Some(6)
            );
            assert_eq!(
                resolved(grammar, source, "helper(first)", 0, "helper"),
                Some(10)
            );
            assert_eq!(
                resolved(grammar, source, "report(error)", 0, "error"),
                Some(7)
            );
            assert_eq!(resolved(grammar, source, "obj.first", 0, "first"), None);
            assert_eq!(
                resolved(grammar, source, "return first", 0, "first"),
                Some(10)
            );
        }
        let typed = "function typed(count: number, label?: string) { return count + label; }\n";
        for grammar in [&TYPESCRIPT_MODE, &TSX_MODE] {
            assert_eq!(
                resolved(grammar, typed, "count + label", 0, "count"),
                Some(1)
            );
            assert_eq!(resolved(grammar, typed, "+ label", 0, "label"), Some(1));
        }
    }

    #[test]
    fn go_bindings_resolve_by_scope() {
        let source = "\
package main

func run(items []string, extra ...int) int {
\tcount, err := parse(items)
\tvar total int
\tfor index, item := range items {
\t\ttotal += len(item) + index
\t}
\tswitch value := thing.(type) {
\tcase int:
\t\treturn value
\t}
\treturn count + total + len(extra) + helper(err)
}

func helper(err error) int { return 0 }
";
        let go = &GO_MODE;
        assert_eq!(resolved(go, source, "parse(items)", 0, "items"), Some(3));
        assert_eq!(resolved(go, source, "len(item)", 0, "item"), Some(6));
        assert_eq!(resolved(go, source, "+ index", 0, "index"), Some(6));
        assert_eq!(resolved(go, source, "total +=", 0, "total"), Some(5));
        assert_eq!(resolved(go, source, "return value", 0, "value"), Some(9));
        assert_eq!(resolved(go, source, "count + total", 0, "count"), Some(4));
        assert_eq!(resolved(go, source, "len(extra)", 0, "extra"), Some(3));
        assert_eq!(resolved(go, source, "helper(err)", 0, "err"), Some(4));
        assert_eq!(resolved(go, source, "helper(err)", 0, "helper"), Some(16));
    }

    #[test]
    fn elisp_bindings_resolve_by_scope() {
        let source = "\
(defvar ov-count 0)

(defun ov-run (file &optional count)
  (let ((buffer (find-file file))
        (count (or count ov-count)))
    (dolist (line (ov-lines buffer))
      (ov-show line count))
    (when-let ((name (buffer-name buffer)))
      (message name))
    (lambda (count) count)
    (ov-run file count)))
";
        let elisp = &EMACS_LISP_MODE;
        assert_eq!(
            resolved(elisp, source, "(find-file file)", 0, "file"),
            Some(3)
        );
        assert_eq!(resolved(elisp, source, "(or count", 0, "count"), Some(3));
        assert_eq!(
            resolved(elisp, source, "count ov-count", 0, "ov-count"),
            Some(1)
        );
        assert_eq!(
            resolved(elisp, source, "(ov-lines buffer)", 0, "buffer"),
            Some(4)
        );
        assert_eq!(resolved(elisp, source, "line count))", 0, "line"), Some(6));
        assert_eq!(resolved(elisp, source, "line count))", 0, "count"), Some(5));
        assert_eq!(
            resolved(elisp, source, "(message name)", 0, "name"),
            Some(8)
        );
        assert_eq!(
            resolved(elisp, source, "(count) count)", 0, "count"),
            Some(10)
        );
        assert_eq!(
            resolved(elisp, source, "(ov-run file", 0, "ov-run"),
            Some(3)
        );
        assert_eq!(
            resolved(elisp, source, "(ov-run file count)", 0, "count"),
            Some(5)
        );
        assert_eq!(resolved(elisp, source, "(message", 0, "message"), None);
        let starred = "(let* ((a 1) (b a)) (list a b))\n";
        assert_eq!(resolved(elisp, starred, "(b a)", 0, "a"), Some(1));
        let plain = "(let ((a 1)) (let ((a 2) (b a)) b))\n";
        let point = plain.find("(b a)").unwrap() + 3;
        let (grammar, language) = elisp.locals().unwrap();
        let byte = resolve(
            grammar,
            &language,
            false,
            plain.as_bytes(),
            point,
            "a",
            &WorkerPermit::for_test(),
        );
        assert_eq!(byte.unwrap(), Some(plain.find("(a 1)").unwrap() + 1));
    }

    /// The 1-based lines of the uses of the binding `name` refers to at the
    /// first occurrence of `at`.
    fn uses(mode: &'static MajorMode, source: &str, at: &str, name: &str) -> Option<Vec<usize>> {
        let point = source.find(at).unwrap() + at.find(name).unwrap_or(0);
        let (grammar, language) = mode.locals().unwrap();
        references(
            grammar,
            &language,
            mode.parses_in_pieces(),
            source.as_bytes(),
            point,
            name,
            &WorkerPermit::for_test(),
        )
        .unwrap()
        .map(|starts| {
            starts
                .into_iter()
                .map(|byte| 1 + source[..byte].matches('\n').count())
                .collect()
        })
    }

    #[test]
    fn references_list_the_uses_of_one_binding() {
        let source = "\
fn run(count: u32) -> u32 {
    let total = count + 1;
    let doubled = total * 2;
    {
        let total = 0;
        total
    }
    total + doubled + other.total
}
fn elsewhere() -> u32 { total }
";
        // The outer `total`: its binding and its uses, not the shadowing
        // block's, not a field, not another function's name.
        assert_eq!(
            uses(&RUST_MODE, source, "total * 2", "total"),
            Some(vec![2, 3, 8])
        );
        // The inner one, from its own use.
        assert_eq!(
            uses(&RUST_MODE, source, "        total\n", "total"),
            Some(vec![5, 6])
        );
        assert_eq!(
            uses(&RUST_MODE, source, "count + 1", "count"),
            Some(vec![1, 2])
        );
        // A field, or a name with no local binding, passes on.
        assert_eq!(uses(&RUST_MODE, source, "other.total", "total"), None);
        assert_eq!(uses(&RUST_MODE, source, "{ total }", "total"), None);
        // A file-level function's uses are another backend's.
        assert_eq!(uses(&RUST_MODE, source, "fn elsewhere", "elsewhere"), None);
    }

    #[test]
    fn review_cases_resolve_to_the_binding_the_language_sees() {
        let guard = "fn f(y: i32) {\n    match o {\n        Some(x) if y > 0 => y,\n        _ => 0,\n    }\n}\n";
        assert_eq!(resolved(&RUST_MODE, guard, "=> y", 0, "y"), Some(1));
        let if_let =
            "fn f(foo: Option<i32>) {\n    if let Some(foo) = foo {\n        foo;\n    }\n}\n";
        assert_eq!(resolved(&RUST_MODE, if_let, "= foo {", 0, "foo"), Some(1));
        assert_eq!(
            resolved(&RUST_MODE, if_let, "        foo;", 0, "foo"),
            Some(2)
        );
        // A later `let` is not seen before it: the name passes on.
        let later =
            "use std::cmp::max;\nfn f(a: i32) {\n    let m = max(a, 1);\n    let max = m;\n}\n";
        assert_eq!(resolved(&RUST_MODE, later, "max(a", 0, "max"), None);
        // Items are hoisted.
        let item = "fn f() -> u32 {\n    LIMIT\n}\nconst LIMIT: u32 = 3;\n";
        assert_eq!(resolved(&RUST_MODE, item, "    LIMIT", 0, "LIMIT"), Some(4));

        let python = "\
x = 1
class C:
    x = 2
    y = x
    def m(self):
        self.a = 1
        cfg.b = x
        return self, arr[i], LATER
    def n(self):
        return m
def f(i, arr, d=x):
    return arr[i]
LATER = 3
";
        assert_eq!(
            resolved(&PYTHON_MODE, python, "return self", 0, "self"),
            Some(5)
        );
        assert_eq!(resolved(&PYTHON_MODE, python, "cfg.b = x", 0, "x"), Some(1));
        assert_eq!(resolved(&PYTHON_MODE, python, "y = x", 0, "x"), Some(3));
        assert_eq!(resolved(&PYTHON_MODE, python, "return m", 0, "m"), None);
        assert_eq!(resolved(&PYTHON_MODE, python, "d=x", 0, "x"), Some(1));
        assert_eq!(
            resolved(&PYTHON_MODE, python, "arr[i]\nLATER", 0, "i"),
            Some(11)
        );
        assert_eq!(
            resolved(&PYTHON_MODE, python, "arr[i]\nLATER", 0, "arr"),
            Some(11)
        );
        assert_eq!(
            resolved(&PYTHON_MODE, python, ", LATER", 0, "LATER"),
            Some(13)
        );

        let script = "function f(a = d, { b = d }) { var later; return [a, b, later, hoisted]; }\nvar hoisted = 1;\nconst d = 2;\n";
        assert_eq!(resolved(&JS_MODE, script, "a = d,", 0, "d"), None);
        assert_eq!(
            resolved(&JS_MODE, script, "hoisted]", 0, "hoisted"),
            Some(2)
        );
        assert_eq!(resolved(&JS_MODE, script, "b, later", 0, "b"), Some(1));
    }

    fn valid_locals_fixture(mode: &'static MajorMode, source: &str) -> String {
        let (_, language) = mode.locals().unwrap();
        let mut parser = Parser::new();
        parser.set_language(&language).unwrap();
        let tree = parser.parse(source, None).unwrap();
        assert!(
            !tree.root_node().has_error(),
            "{} fixture did not parse: {}",
            mode.label,
            tree.root_node().to_sexp()
        );
        tree.root_node().to_sexp()
    }

    #[test]
    fn c_locals_keep_parameters_shadowing_and_loop_lifetimes() {
        let source = "int run(int value) {\n\
    int outer = value;\n\
    {\n\
        int value = outer;\n\
        consume(value);\n\
    }\n\
    for (int index = 0; index < 2; index++) {\n\
        consume(index);\n\
    }\n\
    consume(index);\n\
    return value;\n\
}\n";
        valid_locals_fixture(&C_MODE, source);
        assert_eq!(resolved(&C_MODE, source, "= value", 0, "value"), Some(1));
        assert_eq!(resolved(&C_MODE, source, "= outer", 0, "outer"), Some(2));
        assert_eq!(
            resolved(&C_MODE, source, "consume(value)", 0, "value"),
            Some(4)
        );
        assert_eq!(
            resolved(&C_MODE, source, "consume(index)", 0, "index"),
            Some(7)
        );
        assert_eq!(
            resolved(&C_MODE, source, "consume(index)", 1, "index"),
            None
        );
        assert_eq!(
            resolved(&C_MODE, source, "return value", 0, "value"),
            Some(1)
        );

        let initializer = "int run(int value) {\n    {\n        int value = value + 1;\n        consume(value);\n    }\n    return value;\n}\n";
        valid_locals_fixture(&C_MODE, initializer);
        // C's new name is already in scope in its own initializer.
        assert_eq!(
            resolved(&C_MODE, initializer, "= value", 0, "value"),
            Some(3)
        );
        assert_eq!(
            resolved(&C_MODE, initializer, "consume(value)", 0, "value"),
            Some(3)
        );
        assert_eq!(
            resolved(&C_MODE, initializer, "return value", 0, "value"),
            Some(1)
        );

        let later =
            "int run(void) {\n    consume(later);\n    int later = 1;\n    consume(later);\n}\n";
        valid_locals_fixture(&C_MODE, later);
        assert_eq!(resolved(&C_MODE, later, "consume(later)", 0, "later"), None);
        assert_eq!(
            resolved(&C_MODE, later, "consume(later)", 1, "later"),
            Some(3)
        );
    }

    #[test]
    fn bash_expansions_resolve_local_declarations_without_literal_words() {
        let source = "value=outer\n\
run() {\n\
    local value=$value\n\
    { echo \"$value\"; }\n\
    echo value\n\
}\n\
echo \"$value\"\n";
        valid_locals_fixture(&BASH_MODE, source);
        assert_eq!(resolved(&BASH_MODE, source, "=$value", 0, "value"), Some(1));
        assert_eq!(
            resolved(&BASH_MODE, source, "echo \"$value\"", 0, "value"),
            Some(3)
        );
        assert_eq!(
            resolved(&BASH_MODE, source, "echo \"$value\"", 1, "value"),
            Some(1)
        );
        assert_eq!(resolved(&BASH_MODE, source, "echo value", 0, "value"), None);
        assert_eq!(resolved(&BASH_MODE, source, "run()", 0, "run"), None);
    }

    #[test]
    fn nushell_bindings_keep_initializer_and_closure_scopes() {
        let source = concat!(
            "let value = 1\n",
            "def run [value: int] {\n",
            "    let value = $value + 1\n",
            "    let closure = {|value| $value}\n",
            "    $value\n",
            "}\n",
            "$value\n",
        );
        let syntax = valid_locals_fixture(&NUSHELL_MODE, source);
        assert_eq!(
            resolved(&NUSHELL_MODE, source, "= $value", 0, "value"),
            Some(2)
        );
        assert_eq!(
            resolved(&NUSHELL_MODE, source, "| $value}", 0, "value"),
            Some(4)
        );
        assert_eq!(
            resolved(&NUSHELL_MODE, source, "    $value", 0, "value"),
            Some(3),
            "Nu fixture syntax: {syntax}"
        );
        assert_eq!(
            resolved(&NUSHELL_MODE, source, "}\n$value", 0, "value"),
            Some(1)
        );
        assert_eq!(resolved(&NUSHELL_MODE, source, "def run", 0, "run"), None);
    }

    #[test]
    fn lean_parameters_let_initializers_and_lambdas_keep_their_scopes() {
        let source = concat!(
            "def run (value : Nat) :=\n",
            "  let value := value + 1;\n",
            "  let apply := fun value => value;\n",
            "  apply value\n",
        );
        valid_locals_fixture(&LEAN_MODE, source);
        assert_eq!(
            resolved(&LEAN_MODE, source, ":= value", 0, "value"),
            Some(1)
        );
        assert_eq!(
            resolved(&LEAN_MODE, source, "=> value", 0, "value"),
            Some(3)
        );
        assert_eq!(
            resolved(&LEAN_MODE, source, "apply value", 0, "value"),
            Some(2)
        );
        assert_eq!(
            resolved(&LEAN_MODE, source, "apply value", 0, "apply"),
            Some(3)
        );
        assert_eq!(resolved(&LEAN_MODE, source, "def run", 0, "run"), None);

        // A dotted declaration does not introduce its qualifier as a local.
        let qualified = "def Foo.bar := 1\ndef run := Foo\n";
        valid_locals_fixture(&LEAN_MODE, qualified);
        assert_eq!(resolved(&LEAN_MODE, qualified, ":= Foo", 0, "Foo"), None);
    }
}
