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

/// Deepest listed JSON nesting. Containers below it are summarised by one
/// marker entry so neither the walk nor the qualified names grow with the
/// input.
const JSON_MAX_DEPTH: usize = 256;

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
        let parent_name = parent.map_or(String::new(), |index| result[index].qualified.clone());
        if depth >= JSON_MAX_DEPTH {
            // One marker for the whole file, in place of everything deeper.
            if !truncated {
                truncated = true;
                let entry =
                    Entry::named(format!("… nesting beyond {JSON_MAX_DEPTH} levels omitted"));
                push(result, item.span, depth, entry, &parent_name);
            }
            continue;
        }
        let index = push(result, item.span, depth, item.entry, &parent_name);
        stack.push(JsonFrame {
            items: json_items(item.value, source).into_iter(),
            depth: depth + 1,
            parent: Some(index),
        });
    }
}

pub(crate) fn json(root: Node<'_>, source: &[u8]) -> Vec<Symbol> {
    let mut result = Vec::new();
    if let Some(value) = root.named_child(0) {
        json_outline(value, source, &mut result);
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
    toml_scanning(root, source, || {})
}

// Observe parent-key probes and table registration for deterministic scaling tests.
// The production instantiation has a zero-sized no-op observer.
fn toml_scanning(root: Node<'_>, source: &[u8], mut parent_step: impl FnMut()) -> Vec<Symbol> {
    let mut result = Vec::new();
    // Each table's key length, outline index and parent table's position.
    // Historical records retain the ancestor chains of earlier array elements.
    let mut tables: Vec<(usize, usize, Option<usize>)> = Vec::new();
    let mut latest = std::collections::HashMap::<Vec<String>, usize>::new();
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
        // Match the old reverse search's most recent proper prefix, which
        // can be shorter than an older, deeper prefix after a branch reopens.
        let parent = (1..path.len())
            .filter_map(|length| {
                parent_step();
                latest.get(&path[..length]).copied()
            })
            .max();
        let (depth, parent_name, own_name) =
            if let Some((prefix_length, index, _)) = parent.map(|position| &tables[position]) {
                (
                    result[*index].depth + 1,
                    result[*index].qualified.clone(),
                    path[*prefix_length..].join("."),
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
        parent_step();
        let length = path.len();
        latest.insert(path, tables.len());
        tables.push((length, index, parent));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(source: &str) -> tree_sitter::Tree {
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_toml_ng::LANGUAGE.into())
            .unwrap();
        let tree = parser.parse(source, None).unwrap();
        assert!(!tree.root_node().has_error());
        tree
    }

    fn expected(
        label: &str,
        name: &str,
        parent: &str,
        aliases: &[&str],
        depth: usize,
        lines: std::ops::RangeInclusive<usize>,
    ) -> Symbol {
        Symbol {
            label: label.to_owned(),
            name: name.to_owned(),
            qualified: if parent.is_empty() {
                label.to_owned()
            } else {
                format!("{parent} / {label}")
            },
            aliases: aliases.iter().map(|alias| (*alias).to_owned()).collect(),
            depth,
            line: *lines.start(),
            end_line: *lines.end(),
            ..Default::default()
        }
    }

    #[test]
    fn flat_table_parent_work_grows_linearly() {
        for count in [16, 32, 64, 128, 256] {
            let source: String = (0..count)
                .map(|index| format!("[table{index}]\n"))
                .collect();
            let tree = tree(&source);
            let mut steps = 0;
            let symbols = toml_scanning(tree.root_node(), source.as_bytes(), || steps += 1);
            assert_eq!(symbols.len(), count);
            assert!(symbols.iter().all(|symbol| symbol.depth == 0));
            assert!(
                steps <= 2 * count,
                "tables={count}, parent operations={steps}"
            );
            assert_eq!(steps, count);

            // A fixed child must still find the earliest flat table without
            // walking past all the unrelated tables declared after it.
            let source = source + "[table0.child]\n";
            let parsed = self::tree(&source);
            let mut steps = 0;
            let symbols = toml_scanning(parsed.root_node(), source.as_bytes(), || steps += 1);
            assert_eq!(steps, count + 2);
            assert_eq!(symbols[count].qualified, "table table0 / table child");
            assert_eq!(symbols[0].end_line, count + 1);
        }
    }

    #[test]
    fn flat_and_reopened_table_fixtures_preserve_all_symbol_facts() {
        let flat = "[a]\nx = 1\n[b]\ny = 2\n";
        assert_eq!(
            toml(tree(flat).root_node(), flat.as_bytes()),
            [
                expected("table a", "a", "", &[], 0, 1..=2),
                expected("x", "x", "table a", &[], 1, 2..=2),
                expected("table b", "b", "", &[], 0, 3..=4),
                expected("y", "y", "table b", &[], 1, 4..=4),
            ]
        );
        let nested =
            "[a.b]\nv = 1\n[a]\nroot = 2\n[a.b.c]\nleaf = 3\n[other]\nkey = 4\n[a.d]\nlast = 5\n";
        assert_eq!(
            toml(tree(nested).root_node(), nested.as_bytes()),
            [
                expected("table a.b", "a.b", "", &[], 0, 1..=2),
                expected("v", "v", "table a.b", &[], 1, 2..=2),
                expected("table a", "a", "", &[], 0, 3..=10),
                expected("root", "root", "table a", &[], 1, 4..=4),
                expected("table b.c", "b.c", "table a", &[], 1, 5..=6),
                expected("leaf", "leaf", "table a / table b.c", &[], 2, 6..=6),
                expected("table other", "other", "", &[], 0, 7..=8),
                expected("key", "key", "table other", &[], 1, 8..=8),
                expected("table d", "d", "table a", &[], 1, 9..=10),
                expected("last", "last", "table a / table d", &[], 2, 10..=10),
            ]
        );
    }

    #[test]
    fn quoted_paths_and_array_elements_preserve_all_symbol_facts() {
        let distinct = "[\"a.b\"]\nquoted = 1\n[a.b]\nnested = 2\n[\"a.b\".child]\nleaf = 3\n[a.b.child]\nleaf = 4\n";
        assert_eq!(
            toml(tree(distinct).root_node(), distinct.as_bytes()),
            [
                expected("table a.b", "a.b", "", &[], 0, 1..=6),
                expected("quoted", "quoted", "table a.b", &[], 1, 2..=2),
                expected("table a.b", "a.b", "", &[], 0, 3..=8),
                expected("nested", "nested", "table a.b", &[], 1, 4..=4),
                expected("table child", "child", "table a.b", &[], 1, 5..=6),
                expected("leaf", "leaf", "table a.b / table child", &[], 2, 6..=6),
                expected("table child", "child", "table a.b", &[], 1, 7..=8),
                expected("leaf", "leaf", "table a.b / table child", &[], 2, 8..=8),
            ]
        );
        let source = "[\"host.name\"]\nv = 1\n[\"host.name\".child]\nactive = true\n[[items]]\nname = \"first\"\n[items.sub]\nx = 1\n[[items]]\nname = \"second\"\n[items.sub.deep]\ny = 2\n";
        assert_eq!(
            toml(tree(source).root_node(), source.as_bytes()),
            [
                expected("table host.name", "host.name", "", &[], 0, 1..=4),
                expected("v", "v", "table host.name", &[], 1, 2..=2),
                expected("table child", "child", "table host.name", &[], 1, 3..=4),
                expected(
                    "active",
                    "active",
                    "table host.name / table child",
                    &[],
                    2,
                    4..=4
                ),
                expected("array items · first", "items", "", &["first"], 0, 5..=8),
                expected("name", "name", "array items · first", &[], 1, 6..=6),
                expected("table sub", "sub", "array items · first", &[], 1, 7..=8),
                expected("x", "x", "array items · first / table sub", &[], 2, 8..=8),
                expected("array items · second", "items", "", &["second"], 0, 9..=12),
                expected("name", "name", "array items · second", &[], 1, 10..=10),
                expected(
                    "table sub.deep",
                    "sub.deep",
                    "array items · second",
                    &[],
                    1,
                    11..=12
                ),
                expected(
                    "y",
                    "y",
                    "array items · second / table sub.deep",
                    &[],
                    2,
                    12..=12
                ),
            ]
        );
    }
}
