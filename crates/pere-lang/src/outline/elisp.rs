//! Top-level Elisp definitions, with nested forms inside grouping constructs.

use super::Symbol;
use tree_sitter::{Node, TreeCursor};

fn text<'a>(node: Node<'_>, source: &'a [u8]) -> &'a str {
    std::str::from_utf8(&source[node.byte_range()]).unwrap_or("")
}

fn head<'a>(node: Node<'_>, source: &'a [u8]) -> &'a str {
    text(node, source)
        .trim_start_matches('(')
        .split(|ch: char| ch.is_whitespace() || ch == ')')
        .next()
        .unwrap_or("")
}

fn definition(node: Node<'_>, source: &[u8]) -> Option<(String, String)> {
    let form = head(node, source);
    if !matches!(
        form,
        "defun"
            | "defsubst"
            | "defmacro"
            | "defvar"
            | "defconst"
            | "defcustom"
            | "defgroup"
            | "defface"
            | "defalias"
            | "cl-defstruct"
            | "cl-defun"
            | "cl-defmacro"
            | "cl-defmethod"
            | "define-minor-mode"
            | "define-derived-mode"
            | "define-globalized-minor-mode"
            | "use-package"
    ) {
        return None;
    }
    let name = node.child_by_field_name("name").or_else(|| {
        // The first form after the head: a symbol, a quoted symbol
        // (`(defalias 'name …)`) or a list whose head is the name
        // (`(cl-defstruct (name options…) …)`).
        let mut cursor = node.walk();
        let mut children = node.named_children(&mut cursor);
        let first = children.next()?;
        let candidate = if first.kind() == "symbol" && text(first, source) == form {
            children.next()?
        } else {
            first
        };
        match candidate.kind() {
            "symbol" => Some(candidate),
            _ => {
                let mut inner = candidate.walk();
                candidate
                    .named_children(&mut inner)
                    .find(|child| child.kind() == "symbol")
            }
        }
    })?;
    let name = text(name, source);
    (!name.is_empty()).then(|| (format!("{form} {name}"), name.to_owned()))
}

/// At most this many grouping forms are opened along one path. Further
/// groups are skipped, with one omission marker for the file. Definitions
/// remain flat; grouping depth never becomes symbol depth or qualified text.
/// How deep grouping forms nest before the outline stops descending.
pub const MAX_GROUPING_DEPTH: usize = 256;

/// A group's remaining children in source order. The cursor owns only its
/// local traversal state; the bounded Vec holds all ancestry on the heap.
struct Children<'tree> {
    cursor: TreeCursor<'tree>,
    started: bool,
}

impl<'tree> Children<'tree> {
    fn new(node: Node<'tree>) -> Self {
        Self {
            cursor: node.walk(),
            started: false,
        }
    }

    fn next(&mut self) -> Option<Node<'tree>> {
        let next = if self.started {
            self.cursor.goto_next_sibling()
        } else {
            self.started = true;
            self.cursor.goto_first_child()
        };
        next.then(|| self.cursor.node())
    }
}

fn push(node: Node<'_>, label: String, name: String, result: &mut Vec<Symbol>) {
    result.push(Symbol {
        preamble: false,
        start_byte: node.start_byte(),
        label_spans: Vec::new(),
        qualified_spans: Vec::new(),
        line: node.start_position().row + 1,
        end_line: node.end_position().row + usize::from(node.end_position().column > 0),
        depth: 0,
        qualified: label.clone(),
        label,
        name,
        aliases: Vec::new(),
        scope: None,
    });
}

pub fn outline(root: Node<'_>, source: &[u8]) -> Vec<Symbol> {
    let mut result = Vec::new();
    let mut stack = vec![Children::new(root)];
    let mut omitted = false;
    while let Some(children) = stack.last_mut() {
        let Some(node) = children.next() else {
            stack.pop();
            continue;
        };
        if !node.is_named() || node.kind() == "symbol" {
            continue;
        }
        if let Some((label, name)) = definition(node, source) {
            push(node, label, name, &mut result);
        } else if matches!(
            head(node, source),
            "progn" | "eval-and-compile" | "with-eval-after-load"
        ) {
            // The root frame is not a grouping form. At the limit its
            // definitions still count, but opening another group does not.
            if stack.len() > MAX_GROUPING_DEPTH {
                if !omitted {
                    let label = format!("… grouping beyond {MAX_GROUPING_DEPTH} levels omitted");
                    push(node, label.clone(), label, &mut result);
                    omitted = true;
                }
            } else {
                stack.push(Children::new(node));
            }
        }
    }
    result
}
