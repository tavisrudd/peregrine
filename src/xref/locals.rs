//! `xref-locals`: the binding a name at point refers to within its own
//! buffer, resolved by scope over a tree-sitter parse.
//!
//! A mode supplies a [`LocalsGrammar`]: its grammar, a locals query in
//! the tree-sitter convention (`@local.scope`, `@local.definition`) and a
//! few facts about which nodes bind names. The resolver here is written
//! once: it walks from point's innermost scope outward and takes the first
//! visible definition, so an inner binding shadows an outer one. A name it
//! cannot resolve, such as one imported or defined in another file, passes
//! to the next backend.
//!
//! Capture names the queries use:
//! - `@local.scope`: a node whose extent bounds the bindings made in it.
//! - `@local.definition`: a binding in the innermost scope around it. The
//!   node is a name, or a pattern whose binding names are collected.
//! - `@local.definition.outer`: a binding that belongs to the scope around
//!   the innermost one, such as a function's name, which its callers see
//!   while its parameters stay inside it.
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

/// What a mode tells the locals resolver about its language.
pub(crate) struct LocalsGrammar {
    pub(crate) language: fn() -> Language,
    /// The locals query, in the capture convention described above.
    pub(crate) query: &'static str,
    /// Node kinds that are a bound name inside a definition pattern, and
    /// that a reference resolved by scope has, such as `identifier`.
    pub(crate) binding_kinds: &'static [&'static str],
    /// `(parent kind, field)` positions that hold no binding and no
    /// scoped reference: a struct pattern's type, a default value, the name
    /// after a path separator. The field `*` covers every child.
    pub(crate) non_binding: &'static [(&'static str, &'static str)],
    compiled: OnceLock<Result<Query, String>>,
}

impl LocalsGrammar {
    pub(crate) const fn new(
        language: fn() -> Language,
        query: &'static str,
        binding_kinds: &'static [&'static str],
        non_binding: &'static [(&'static str, &'static str)],
    ) -> Self {
        Self {
            language,
            query,
            binding_kinds,
            non_binding,
            compiled: OnceLock::new(),
        }
    }

    /// The compiled query, built once per process.
    fn compiled(&self) -> Result<&Query, String> {
        self.compiled
            .get_or_init(|| {
                Query::new(&(self.language)(), self.query)
                    .map_err(|error| format!("Locals query: {error}"))
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    fn binds(&self, node: Node<'_>) -> bool {
        self.binding_kinds.contains(&node.kind())
    }

    fn excluded(&self, parent: Node<'_>, field: Option<&str>) -> bool {
        self.non_binding.iter().any(|(kind, excluded)| {
            *kind == parent.kind() && (*excluded == "*" || Some(*excluded) == field)
        })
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
        !self.excluded(parent, field)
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
        let (Some(grammar), Some(source), Some(point)) =
            (query.mode.locals(), query.source.as_deref(), query.point)
        else {
            return Ok(Answer::Pass);
        };
        Ok(
            match resolve(grammar, source, point, &query.identifier, permit)? {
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

/// One binding of the wanted name.
struct Definition {
    start: usize,
    /// Where code begins to see the binding.
    visible_from: usize,
    /// The extent of the scope the binding belongs to.
    scope: (usize, usize),
}

/// The start byte of the binding of `name` that point at byte `point` of
/// `source` sees, or `None` when the buffer does not bind it there.
fn resolve(
    grammar: &LocalsGrammar,
    source: &[u8],
    point: usize,
    name: &str,
    permit: &WorkerPermit,
) -> Result<Option<usize>, String> {
    if source.len() > SOURCE_LIMIT || name.is_empty() {
        return Ok(None);
    }
    let query = grammar.compiled()?;
    let mut parser = Parser::new();
    parser
        .set_language(&(grammar.language)())
        .map_err(|error| format!("Locals grammar: {error}"))?;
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
    while let Some(found) = matches.next() {
        let declared = found
            .captures
            .iter()
            .find(|capture| names[capture.index as usize] == "local.declaration")
            .map(|capture| capture.node.end_byte());
        for capture in found.captures {
            let node = capture.node;
            let outer = match names[capture.index as usize] {
                "local.scope" => {
                    scopes.push((node.start_byte(), node.end_byte()));
                    continue;
                }
                "local.definition" => false,
                "local.definition.outer" => true,
                _ => continue,
            };
            collect(grammar, node, source, name, &mut |start| {
                bindings.push((start, declared.unwrap_or(start), outer))
            });
        }
    }
    permit.check()?;
    // Innermost first: a smaller scope nests inside a larger one.
    scopes.sort_by_key(|(start, end)| (end - start, *start));
    scopes.dedup();
    let innermost = |byte: usize, outside: Option<(usize, usize)>| {
        scopes.iter().copied().find(|&(start, end)| {
            start <= byte
                && byte < end
                && outside.is_none_or(|(inner_start, inner_end)| {
                    start <= inner_start
                        && inner_end <= end
                        && (start, end) != (inner_start, inner_end)
                })
        })
    };
    let definitions: Vec<Definition> = bindings
        .into_iter()
        .filter_map(|(start, visible_from, outer)| {
            let scope = innermost(start, None)?;
            let scope = if outer {
                innermost(start, Some(scope))?
            } else {
                scope
            };
            Some(Definition {
                start,
                visible_from,
                scope,
            })
        })
        .collect();
    let visible = |definition: &&Definition| {
        definition.scope.0 <= reference && reference < definition.scope.1
    };
    let depth = |definition: &Definition| definition.scope.1 - definition.scope.0;
    // A binding made before the reference in the innermost scope wins;
    // failing that, one made later (hoisted functions, a loop that assigns
    // after its first use).
    let before = definitions
        .iter()
        .filter(visible)
        .filter(|definition| definition.start == reference || definition.visible_from <= reference)
        .min_by_key(|definition| (depth(definition), usize::MAX - definition.start));
    let after = || {
        definitions
            .iter()
            .filter(visible)
            .min_by_key(|definition| (depth(definition), definition.start))
    };
    Ok(before.or_else(after).map(|definition| definition.start))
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
        if node.is_named() && !grammar.excluded(parent, cursor.field_name()) {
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

pub(crate) static RUST_LOCALS: LocalsGrammar = LocalsGrammar::new(
    || tree_sitter_rust::LANGUAGE.into(),
    include_str!("locals/rust.scm"),
    &["identifier", "shorthand_field_identifier"],
    &[
        ("tuple_struct_pattern", "type"),
        ("struct_pattern", "type"),
        ("scoped_identifier", "*"),
        ("scoped_type_identifier", "*"),
        ("parameter", "type"),
        ("macro_invocation", "macro"),
    ],
);

pub(crate) static PYTHON_LOCALS: LocalsGrammar = LocalsGrammar::new(
    || tree_sitter_python::LANGUAGE.into(),
    include_str!("locals/python.scm"),
    &["identifier"],
    &[
        ("attribute", "attribute"),
        ("keyword_argument", "name"),
        ("default_parameter", "value"),
        ("typed_parameter", "type"),
        ("typed_default_parameter", "type"),
        ("typed_default_parameter", "value"),
        ("subscript", "*"),
        ("dotted_name", "*"),
    ],
);

const SCRIPT_NON_BINDING: &[(&str, &str)] = &[
    ("assignment_pattern", "right"),
    ("object_assignment_pattern", "right"),
    ("required_parameter", "type"),
    ("required_parameter", "value"),
    ("optional_parameter", "type"),
    ("optional_parameter", "value"),
    ("member_expression", "property"),
];

const SCRIPT_BINDINGS: &[&str] = &["identifier", "shorthand_property_identifier_pattern"];

pub(crate) static JS_LOCALS: LocalsGrammar = LocalsGrammar::new(
    || tree_sitter_javascript::LANGUAGE.into(),
    include_str!("locals/javascript.scm"),
    SCRIPT_BINDINGS,
    SCRIPT_NON_BINDING,
);

pub(crate) static TYPESCRIPT_LOCALS: LocalsGrammar = LocalsGrammar::new(
    || tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
    concat!(
        include_str!("locals/javascript.scm"),
        include_str!("locals/typescript.scm")
    ),
    SCRIPT_BINDINGS,
    SCRIPT_NON_BINDING,
);

pub(crate) static TSX_LOCALS: LocalsGrammar = LocalsGrammar::new(
    || tree_sitter_typescript::LANGUAGE_TSX.into(),
    concat!(
        include_str!("locals/javascript.scm"),
        include_str!("locals/typescript.scm")
    ),
    SCRIPT_BINDINGS,
    SCRIPT_NON_BINDING,
);

pub(crate) static GO_LOCALS: LocalsGrammar = LocalsGrammar::new(
    || tree_sitter_go::LANGUAGE.into(),
    include_str!("locals/go.scm"),
    &["identifier"],
    &[],
);

pub(crate) static ELISP_LOCALS: LocalsGrammar = LocalsGrammar::new(
    || tree_sitter_elisp::LANGUAGE.into(),
    include_str!("locals/elisp.scm"),
    &["symbol"],
    &[],
);

#[cfg(test)]
mod tests {
    use super::*;

    /// The 1-based line `name`'s reference resolves to, with point at the
    /// start of the `nth` occurrence of `at` in `source` plus `offset`.
    fn resolved(
        grammar: &LocalsGrammar,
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
        resolve(
            grammar,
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
            parser.set_language(&(RUST_LOCALS.language)()).unwrap();
            let tree = parser.parse(&source, None).unwrap();
            println!("parse alone: {:?}", started.elapsed());
            drop(tree);
            let started = std::time::Instant::now();
            let found = resolve(
                &RUST_LOCALS,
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
        for grammar in [
            &RUST_LOCALS,
            &PYTHON_LOCALS,
            &JS_LOCALS,
            &TYPESCRIPT_LOCALS,
            &TSX_LOCALS,
            &GO_LOCALS,
            &ELISP_LOCALS,
        ] {
            grammar.compiled().unwrap();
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
        let rust = &RUST_LOCALS;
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
        let rust = &RUST_LOCALS;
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
        let python = &PYTHON_LOCALS;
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
        for grammar in [&JS_LOCALS, &TYPESCRIPT_LOCALS, &TSX_LOCALS] {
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
        for grammar in [&TYPESCRIPT_LOCALS, &TSX_LOCALS] {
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
        let go = &GO_LOCALS;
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
        let elisp = &ELISP_LOCALS;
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
        let byte = resolve(
            elisp,
            plain.as_bytes(),
            point,
            "a",
            &WorkerPermit::for_test(),
        );
        assert_eq!(byte.unwrap(), Some(plain.find("(a 1)").unwrap() + 1));
    }
}
