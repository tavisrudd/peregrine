//! The JSON outline walk as it was before the cursor walk (C1123), kept
//! verbatim as the parity oracle: node API calls, one cursor and one item
//! list per container, every key decoded through serde. Not used outside
//! tests.

use pere_lang::outline::data::{Entry, JSON_MAX_DEPTH, push, text};
use pere_syntax::outline::Symbol;
use tree_sitter::Node;

fn compact(value: &str) -> String {
    let mut label: String = value.chars().take(72).collect();
    if value.chars().count() > 72 {
        label.push('…');
    }
    label
}

fn json_string(node: Node<'_>, source: &[u8]) -> String {
    serde_json::from_slice::<String>(&source[node.byte_range()])
        .unwrap_or_else(|_| text(node, source).trim_matches('"').to_owned())
}

fn object_name(node: Node<'_>, source: &[u8]) -> Option<String> {
    let mut cursor = node.walk();
    for pair in node
        .named_children(&mut cursor)
        .filter(|child| child.kind() == "pair")
    {
        let (Some(key), Some(value)) = (
            pair.child_by_field_name("key"),
            pair.child_by_field_name("value"),
        ) else {
            continue;
        };
        let key = json_string(key, source);
        if matches!(key.as_str(), "name" | "label" | "id" | "title" | "key")
            && value.kind() == "string"
        {
            return Some(compact(&json_string(value, source)));
        }
    }
    None
}

/// One listed container child: the node the entry spans, its entry, and the
/// container whose children come next.
struct JsonItem<'t> {
    span: Node<'t>,
    entry: Entry,
    value: Node<'t>,
}

/// The container children of an object or array that the outline lists.
fn json_items<'t>(node: Node<'t>, source: &[u8]) -> Vec<JsonItem<'t>> {
    let mut items = Vec::new();
    let mut cursor = node.walk();
    match node.kind() {
        "object" => {
            for pair in node
                .named_children(&mut cursor)
                .filter(|child| child.kind() == "pair")
            {
                let (Some(key), Some(value)) = (
                    pair.child_by_field_name("key"),
                    pair.child_by_field_name("value"),
                ) else {
                    continue;
                };
                if matches!(value.kind(), "object" | "array") {
                    let label = compact(&json_string(key, source));
                    items.push(JsonItem {
                        span: pair,
                        entry: Entry::named(label),
                        value,
                    });
                }
            }
        }
        "array" => {
            for (number, value) in node.named_children(&mut cursor).enumerate() {
                if !matches!(value.kind(), "object" | "array") {
                    continue;
                }
                let position = format!("[{number}]");
                let entry = match object_name(value, source) {
                    Some(name) => Entry {
                        label: format!("{position} {name}"),
                        name,
                        aliases: vec![position],
                    },
                    None => Entry::named(position),
                };
                items.push(JsonItem {
                    span: value,
                    entry,
                    value,
                });
            }
        }
        _ => {}
    }
    items
}

/// A container being listed: its remaining items, their depth and the symbol
/// they nest under. Frames live on the heap, so nesting depth costs no thread
/// stack, and each holds only its parent's index, not its ancestry.
struct JsonFrame<'t> {
    items: std::vec::IntoIter<JsonItem<'t>>,
    depth: usize,
    parent: Option<usize>,
}

fn json_outline(root: Node<'_>, source: &[u8], result: &mut Vec<Symbol>) {
    let mut stack = vec![JsonFrame {
        items: json_items(root, source).into_iter(),
        depth: 0,
        parent: None,
    }];
    let mut truncated = false;
    while let Some(frame) = stack.last_mut() {
        let (depth, parent) = (frame.depth, frame.parent);
        let Some(item) = frame.items.next() else {
            stack.pop();
            continue;
        };
        if depth >= JSON_MAX_DEPTH {
            // One marker for the whole file, in place of everything deeper.
            if !truncated {
                truncated = true;
                let entry =
                    Entry::named(format!("… nesting beyond {JSON_MAX_DEPTH} levels omitted"));
                push(result, item.span, depth, entry, parent);
            }
            continue;
        }
        let index = push(result, item.span, depth, item.entry, parent);
        stack.push(JsonFrame {
            items: json_items(item.value, source).into_iter(),
            depth: depth + 1,
            parent: Some(index),
        });
    }
}

pub(super) fn json(root: Node<'_>, source: &[u8]) -> Vec<Symbol> {
    let mut result = Vec::new();
    if let Some(value) = root.named_child(0) {
        json_outline(value, source, &mut result);
    }
    result
}
