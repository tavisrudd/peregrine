//! Structural outlines for data files. Keep only navigable containers in JSON;
//! TOML tables and keys are useful anchors even when their values are scalars.

use super::Symbol;
use tree_sitter::Node;

fn end_line(node: Node<'_>) -> usize {
    node.end_position().row + usize::from(node.end_position().column > 0)
}

fn text<'a>(node: Node<'_>, source: &'a [u8]) -> &'a str {
    std::str::from_utf8(&source[node.byte_range()]).unwrap_or("")
}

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

/// The label shown for an entry and the names a `symbol:` path segment
/// matches for it.
struct Entry {
    label: String,
    name: String,
    aliases: Vec<String>,
}

impl Entry {
    fn named(name: String) -> Self {
        Self {
            label: name.clone(),
            name,
            aliases: Vec::new(),
        }
    }
}

fn push(
    result: &mut Vec<Symbol>,
    node: Node<'_>,
    depth: usize,
    entry: Entry,
    parent: &str,
) -> usize {
    let Entry {
        label,
        name,
        aliases,
    } = entry;
    let qualified = if parent.is_empty() {
        label.clone()
    } else {
        format!("{parent} / {label}")
    };
    result.push(Symbol {
        preamble: false,
        label_spans: Vec::new(),
        qualified_spans: Vec::new(),
        line: node.start_position().row + 1,
        end_line: end_line(node),
        depth,
        label,
        qualified,
        name,
        aliases,
        scope: None,
    });
    result.len() - 1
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

fn json_children(
    node: Node<'_>,
    source: &[u8],
    depth: usize,
    parent: &str,
    result: &mut Vec<Symbol>,
) {
    match node.kind() {
        "object" => {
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
                if !matches!(value.kind(), "object" | "array") {
                    continue;
                }
                let label = compact(&json_string(key, source));
                let index = push(result, pair, depth, Entry::named(label), parent);
                let qualified = result[index].qualified.clone();
                json_children(value, source, depth + 1, &qualified, result);
            }
        }
        "array" => {
            let mut cursor = node.walk();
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
                let index = push(result, value, depth, entry, parent);
                let qualified = result[index].qualified.clone();
                json_children(value, source, depth + 1, &qualified, result);
            }
        }
        _ => {}
    }
}

pub(crate) fn json(root: Node<'_>, source: &[u8]) -> Vec<Symbol> {
    let mut result = Vec::new();
    if let Some(value) = root.named_child(0) {
        json_children(value, source, 0, "", &mut result);
    }
    result
}

fn toml_pair(node: Node<'_>, source: &[u8], depth: usize, parent: &str, result: &mut Vec<Symbol>) {
    let Some(key) = node.named_child(0) else {
        return;
    };
    let label = compact(text(key, source).trim());
    if !label.is_empty() {
        push(result, node, depth, Entry::named(label), parent);
    }
}

fn table_path(node: Node<'_>, source: &[u8]) -> Vec<String> {
    fn collect(node: Node<'_>, source: &[u8], path: &mut Vec<String>) {
        match node.kind() {
            "bare_key" | "quoted_key" => {
                path.push(text(node, source).trim_matches(['"', '\'']).to_owned());
            }
            "dotted_key" => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    collect(child, source, path);
                }
            }
            _ => {}
        }
    }
    let mut path = Vec::new();
    if let Some(key) = node.named_child(0) {
        collect(key, source, &mut path);
    }
    path
}

fn table_name(node: Node<'_>, source: &[u8]) -> Option<String> {
    let mut cursor = node.walk();
    for pair in node
        .named_children(&mut cursor)
        .filter(|child| child.kind() == "pair")
    {
        let Some(key) = pair.named_child(0) else {
            continue;
        };
        if !matches!(text(key, source), "name" | "id" | "label") {
            continue;
        }
        let Some(value) = pair.named_child(1) else {
            continue;
        };
        if value.kind() == "string" {
            return Some(compact(text(value, source).trim_matches(['"', '\''])));
        }
    }
    None
}

pub(crate) fn toml(root: Node<'_>, source: &[u8]) -> Vec<Symbol> {
    let mut result = Vec::new();
    // Each table's key path, its outline index, and its parent table's
    // position in this list.
    let mut tables: Vec<(Vec<String>, usize, Option<usize>)> = Vec::new();
    let mut cursor = root.walk();
    for node in root.named_children(&mut cursor) {
        if node.kind() == "pair" {
            toml_pair(node, source, 0, "", &mut result);
            continue;
        }
        if !matches!(node.kind(), "table" | "table_array_element") {
            continue;
        }
        let path = table_path(node, source);
        if path.is_empty() {
            continue;
        }
        let parent = tables.iter().rposition(|(candidate, _, _)| {
            candidate.len() < path.len() && path.starts_with(candidate)
        });
        let (depth, parent_name, own_name) =
            if let Some((candidate, index, _)) = parent.map(|position| &tables[position]) {
                (
                    result[*index].depth + 1,
                    result[*index].qualified.clone(),
                    path[candidate.len()..].join("."),
                )
            } else {
                (0, String::new(), path.join("."))
            };
        let kind = if node.kind() == "table_array_element" {
            "array"
        } else {
            "table"
        };
        let mut entry = Entry {
            label: format!("{kind} {own_name}"),
            name: own_name,
            aliases: Vec::new(),
        };
        if node.kind() == "table_array_element" {
            if let Some(name) = table_name(node, source) {
                entry.label.push_str(&format!(" · {name}"));
                entry.aliases.push(name);
            }
        }
        let index = push(&mut result, node, depth, entry, &parent_name);
        // Only the enclosing chain grows: an earlier sibling element of the
        // same array table shares the key prefix but does not contain this one.
        let mut ancestor = parent;
        while let Some(position) = ancestor {
            let (_, parent_index, next) = &tables[position];
            result[*parent_index].end_line = result[*parent_index].end_line.max(end_line(node));
            ancestor = *next;
        }
        let qualified = result[index].qualified.clone();
        let mut child_cursor = node.walk();
        for pair in node
            .named_children(&mut child_cursor)
            .filter(|child| child.kind() == "pair")
        {
            toml_pair(pair, source, depth + 1, &qualified, &mut result);
        }
        tables.push((path, index, parent));
    }
    result
}
