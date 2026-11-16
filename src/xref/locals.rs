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
use crate::mode::ModeCapabilities as _;
use crate::worker::WorkerPermit;
use pere_core::mode::MajorMode;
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

/// `LocalsGrammar` is the capability key of a mode's locals query
/// ([`pere_core::mode::MajorMode::get`]).
impl pere_core::capability::Capability for LocalsGrammar {
    type Value = Self;
}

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
        if around.len() <= source.len() / 4
            && let Some(tree) = parse_clean(&[around])?
        {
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
    let mut tree = None;
    if partial && let Some(items) = relevant_items(source, point, name) {
        tree = parse_clean(&items)?;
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
        .map_or_default(|newline| newline + 1);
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
mod tests;
