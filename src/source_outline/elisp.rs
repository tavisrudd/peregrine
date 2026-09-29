//! Top-level Elisp definitions, with nested forms inside grouping constructs.

use super::Symbol;
use tree_sitter::Node;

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
        let mut cursor = node.walk();
        let mut symbols = node
            .named_children(&mut cursor)
            .filter(|child| child.kind() == "symbol");
        let first = symbols.next()?;
        if text(first, source) == form {
            symbols.next()
        } else {
            Some(first)
        }
    })?;
    let name = text(name, source);
    (!name.is_empty()).then(|| (format!("{form} {name}"), name.to_owned()))
}

fn visit(node: Node<'_>, source: &[u8], depth: usize, parent: &str, result: &mut Vec<Symbol>) {
    if let Some((label, name)) = definition(node, source) {
        let qualified = if parent.is_empty() {
            label.clone()
        } else {
            format!("{parent} / {label}")
        };
        result.push(Symbol {
            line: node.start_position().row + 1,
            end_line: node.end_position().row + usize::from(node.end_position().column > 0),
            depth,
            label,
            qualified,
            name,
            aliases: Vec::new(),
            scope: None,
        });
        return;
    }
    if matches!(
        head(node, source),
        "progn" | "eval-and-compile" | "with-eval-after-load"
    ) {
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            if child.kind() != "symbol" {
                visit(child, source, depth, parent, result);
            }
        }
    }
}

pub(super) fn outline(root: Node<'_>, source: &[u8]) -> Vec<Symbol> {
    let mut result = Vec::new();
    let mut cursor = root.walk();
    for node in root.named_children(&mut cursor) {
        visit(node, source, 0, "", &mut result);
    }
    result
}
