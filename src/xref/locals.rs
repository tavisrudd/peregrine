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
use crate::mode::MajorMode;
use crate::tui::keymap::Name;
use crate::worker::WorkerPermit;
use std::{ops::ControlFlow, sync::OnceLock};
use tree_sitter::{
    Language, Node, ParseOptions, Parser, Query, QueryCursor, StreamingIterator, TreeCursor,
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
            match resolve(grammar, &language, source, point, &query.identifier, permit)? {
                Some(byte) => Answer::Found(vec![location(query, source, byte)]),
                None => Answer::Pass,
            },
        )
    }
}

/// The location of the definition starting at `byte` of the origin buffer.
fn location(query: &XrefQuery, source: &[u8], byte: usize) -> Location {
    let line_start = source[..byte]
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |at| at + 1);
    let line_end = source[byte..]
        .iter()
        .position(|byte| *byte == b'\n')
        .map_or(source.len(), |at| byte + at);
    let line = 1 + source[..line_start]
        .iter()
        .filter(|byte| **byte == b'\n')
        .count();
    let text = String::from_utf8_lossy(&source[line_start..line_end]);
    Location {
        path: query.origin.clone(),
        line,
        snippet: crate::input_safety::sanitize_label(text.trim())
            .chars()
            .take(180)
            .collect(),
    }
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

/// The start byte of the binding of `name` that point at byte `point` of
/// `source` sees, or `None` when the buffer does not bind it there, or when
/// point is on a hoisted binding itself, whose other definitions the
/// project search lists.
fn resolve(
    grammar: &LocalsGrammar,
    language: &Language,
    source: &[u8],
    point: usize,
    name: &str,
    permit: &WorkerPermit,
) -> Result<Option<usize>, String> {
    if source.len() > SOURCE_LIMIT || name.is_empty() {
        return Ok(None);
    }
    let Some(query) = grammar.compiled(language) else {
        return Ok(None);
    };
    let mut parser = Parser::new();
    if parser.set_language(language).is_err() {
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
    let Some(tree) = tree else {
        return Ok(None);
    };
    let root = tree.root_node();

    // The reference: the name node at point, if point is on one. A name in
    // a field or path position is not a scoped reference at all.
    let at_point = [point, point.saturating_sub(1)].into_iter().find_map(|at| {
        root.named_descendant_for_byte_range(at, at)
            .filter(|node| node.utf8_text(source).ok() == Some(name))
    });
    let reference = match at_point {
        Some(node) if !grammar.scoped_name(node) => return Ok(None),
        Some(node) => node.start_byte(),
        None => point,
    };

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
    // Innermost first: a smaller scope nests inside a larger one.
    scopes.sort_by_key(|scope| (scope.size(), scope.start));
    scopes.dedup_by_key(|scope| (scope.start, scope.end));
    let innermost = |byte: usize, outside: Option<Scope>| {
        scopes.iter().copied().find(|scope| {
            scope.contains(byte)
                && outside.is_none_or(|inner| {
                    scope.start <= inner.start && inner.end <= scope.end && *scope != inner
                })
        })
    };
    let definitions: Vec<Definition> = bindings
        .into_iter()
        .filter_map(|(start, visible_from, reach)| {
            let scope = innermost(start, None)?;
            let scope = match reach {
                Reach::Outer => innermost(start, Some(scope))?,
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
    if definitions
        .iter()
        .any(|definition| definition.hoisted && definition.start == reference)
    {
        return Ok(None);
    }
    let reference_scope = innermost(reference, None);
    let visible = |definition: &&Definition| {
        definition.scope.contains(reference)
            && (!definition.scope.shallow || reference_scope == Some(definition.scope))
    };
    let depth = |definition: &Definition| definition.scope.size();
    // An ordered binding made before the reference in the innermost scope
    // wins; failing that, a hoisted binding anywhere in the scope.
    let before = definitions
        .iter()
        .filter(visible)
        .filter(|definition| definition.start == reference || definition.visible_from <= reference)
        .min_by_key(|definition| (depth(definition), usize::MAX - definition.start));
    let hoisted = || {
        definitions
            .iter()
            .filter(visible)
            .filter(|definition| definition.hoisted)
            .min_by_key(|definition| (depth(definition), definition.start))
    };
    Ok(before.or_else(hoisted).map(|definition| definition.start))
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
        EMACS_LISP_MODE, GO_MODE, JS_MODE, PYTHON_MODE, RUST_MODE, TSX_MODE, TYPESCRIPT_MODE,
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
        resolve(
            grammar,
            &language,
            source.as_bytes(),
            point,
            name,
            &WorkerPermit::for_test(),
        )
        .unwrap()
        .map(|byte| 1 + source[..byte].matches('\n').count())
    }

    /// Times a resolution at the end of a large source file. Run with
    /// `OV_LOCALS_FILE=src/tui.rs cargo test --release locals_cost -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn locals_cost() {
        let path = std::env::var("OV_LOCALS_FILE").unwrap_or_else(|_| "src/tui.rs".into());
        let source = std::fs::read(&path).unwrap();
        let point = source.len().saturating_sub(10);
        for _ in 0..3 {
            let started = std::time::Instant::now();
            let mut parser = Parser::new();
            parser.set_language(&RUST_MODE.locals().unwrap().1).unwrap();
            let tree = parser.parse(&source, None).unwrap();
            println!("parse alone: {:?}", started.elapsed());
            drop(tree);
            let started = std::time::Instant::now();
            let (grammar, language) = RUST_MODE.locals().unwrap();
            let found = resolve(
                grammar,
                &language,
                &source,
                point,
                "runtime",
                &WorkerPermit::for_test(),
            );
            println!(
                "{path}: {} bytes, {:?}, {:?}",
                source.len(),
                started.elapsed(),
                found
            );
        }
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
            plain.as_bytes(),
            point,
            "a",
            &WorkerPermit::for_test(),
        );
        assert_eq!(byte.unwrap(), Some(plain.find("(a 1)").unwrap() + 1));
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
}
