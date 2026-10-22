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
                let found = candidate
                    .named_children(&mut inner)
                    .find(|child| child.kind() == "symbol");
                found
            }
        }
    })?;
    let name = text(name, source);
    (!name.is_empty()).then(|| (format!("{form} {name}"), name.to_owned()))
}

/// At most this many grouping forms are opened along one path. Further
/// groups are skipped, with one omission marker for the file. Definitions
/// remain flat; grouping depth never becomes symbol depth or qualified text.
const MAX_GROUPING_DEPTH: usize = 256;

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

pub(crate) fn outline(root: Node<'_>, source: &[u8]) -> Vec<Symbol> {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(source: &str) -> Vec<Symbol> {
        let mode = crate::mode::mode_for(std::path::Path::new("grouped.el"));
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&mode.symbols().unwrap().language().unwrap())
            .unwrap();
        let tree = parser.parse(source, None).unwrap();
        assert!(!tree.root_node().has_error());
        outline(tree.root_node(), source.as_bytes())
    }

    fn grouped(depth: usize, body: &str) -> String {
        format!("{}{body}{}", "(progn ".repeat(depth), ")".repeat(depth))
    }

    #[test]
    fn grouping_forms_keep_definition_order_and_labels() {
        let symbols = parsed(
            "(defun root () nil)\n\
(progn (defvar first nil)\n\
  (eval-and-compile (defmacro second () nil)\n\
    (with-eval-after-load 'feature (defalias 'third #'ignore)\n\
      (cl-defstruct (fourth (:constructor create-fourth)) field))\n\
    (defconst fifth nil))\n\
  (defun sixth () (defun hidden () nil)))\n\
(ignore (defun also-hidden () nil))\n\
(defun after () nil)\n",
        );
        let expected = [
            "defun root",
            "defvar first",
            "defmacro second",
            "defalias third",
            "cl-defstruct fourth",
            "defconst fifth",
            "defun sixth",
            "defun after",
        ];
        assert_eq!(
            symbols
                .iter()
                .map(|symbol| symbol.label.as_str())
                .collect::<Vec<_>>(),
            expected
        );
        assert_eq!(
            symbols
                .iter()
                .map(|symbol| symbol.name.as_str())
                .collect::<Vec<_>>(),
            ["root", "first", "second", "third", "fourth", "fifth", "sixth", "after"]
        );
        for symbol in &symbols {
            assert_eq!(symbol.depth, 0);
            assert_eq!(symbol.qualified, symbol.label);
        }
        assert_eq!(
            symbols.iter().map(|symbol| symbol.line).collect::<Vec<_>>(),
            [1, 2, 3, 4, 5, 6, 7, 9]
        );
    }

    #[test]
    fn grouping_limit_keeps_boundary_definitions_and_later_siblings() {
        let within = grouped(MAX_GROUPING_DEPTH, "(defun at-limit () nil)");
        let edge = grouped(
            MAX_GROUPING_DEPTH,
            "(progn (defun hidden () nil)) (defun edge-sibling () nil)",
        );
        let beyond = grouped(MAX_GROUPING_DEPTH + 1, "(defun also-hidden () nil)");
        let symbols = parsed(&format!("{within}\n{edge}\n{beyond}\n(defun tail () nil)"));
        assert_eq!(symbols.len(), 4);
        assert_eq!(symbols[0].label, "defun at-limit");
        assert_eq!(
            symbols[1].label,
            format!("… grouping beyond {MAX_GROUPING_DEPTH} levels omitted")
        );
        assert_eq!(symbols[1].line, 2);
        assert_eq!(symbols[2].label, "defun edge-sibling");
        assert_eq!(symbols[3].label, "defun tail");
        assert!(symbols.iter().all(|symbol| symbol.depth == 0));
    }

    #[test]
    fn deeply_grouped_elisp_survives_a_two_mib_worker_stack() {
        const CHILD: &str = "OV_ELISP_GROUPING_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let source = format!(
                "(defun before () nil)\n{}(defun hidden () nil){}\n(defun after () nil)\n",
                "(progn ".repeat(100_000),
                ")".repeat(100_000),
            );
            let symbols = crate::worker::WorkerJob::spawn("Elisp grouping regression", move |_| {
                let mode = crate::mode::mode_for(std::path::Path::new("deep.el"));
                let mut parser = tree_sitter::Parser::new();
                parser
                    .set_language(&mode.symbols().unwrap().language().unwrap())
                    .unwrap();
                let tree = parser.parse(source.as_bytes(), None).unwrap();
                Ok(outline(tree.root_node(), source.as_bytes()))
            })
            .wait_result()
            .unwrap();
            assert_eq!(symbols.first().unwrap().label, "defun before");
            assert_eq!(symbols.last().unwrap().label, "defun after");
            assert_eq!(symbols.len(), 3);
            assert!(symbols[1].label.contains("omitted"));
            return;
        }
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command.args(["--exact", "source_outline::elisp::tests::deeply_grouped_elisp_survives_a_two_mib_worker_stack", "--nocapture"])
            .env(CHILD, "1")
            .env("RUST_MIN_STACK", (2 * 1024 * 1024).to_string());
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::process::CommandExt;
            // SAFETY: setrlimit reads a stack-allocated plain C structure and
            // takes no locks; suppress a core file if the child aborts.
            unsafe {
                command.pre_exec(|| {
                    let limit = libc::rlimit {
                        rlim_cur: 0,
                        rlim_max: 0,
                    };
                    if libc::setrlimit(libc::RLIMIT_CORE, &limit) == 0 {
                        Ok(())
                    } else {
                        Err(std::io::Error::last_os_error())
                    }
                });
            }
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
