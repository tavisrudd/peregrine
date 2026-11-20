//! Structural outlines for data files. Keep only navigable containers in JSON;
//! TOML tables and keys are useful anchors even when their values are scalars.

use super::Symbol;
use std::borrow::Cow;
use std::num::NonZeroU16;
use tree_sitter::{Node, TreeCursor};

fn end_line(node: Node<'_>) -> usize {
    let end = node.end_position();
    end.row + usize::from(end.column > 0)
}

/// The source text of `node`, or empty when it is not UTF-8.
pub fn text<'a>(node: Node<'_>, source: &'a [u8]) -> &'a str {
    std::str::from_utf8(&source[node.byte_range()]).unwrap_or("")
}

fn compact(value: &str) -> String {
    // At most 72 bytes is at most 72 characters: kept whole, uncounted.
    if value.len() <= 72 {
        return value.to_owned();
    }
    let mut label: String = value.chars().take(72).collect();
    if value.chars().count() > 72 {
        label.push('…');
    }
    label
}

/// A JSON string's value, or its text without quotes when it does not
/// decode. Text without a backslash is its own value (decoding would only
/// strip the quotes or fail), so only escaped strings are decoded.
fn json_string<'a>(node: Node<'_>, source: &'a [u8]) -> Cow<'a, str> {
    let text = text(node, source);
    let unquoted = || Cow::Borrowed(text.trim_matches('"'));
    if !text.contains('\\') {
        return unquoted();
    }
    serde_json::from_str::<String>(text).map_or_else(|_| unquoted(), Cow::Owned)
}

/// The label shown for an entry and the names a `symbol:` path segment
/// matches for it.
pub struct Entry {
    pub label: String,
    pub name: String,
    pub aliases: Vec<String>,
}

impl Entry {
    pub fn named(name: String) -> Self {
        Self {
            label: name.clone(),
            name,
            aliases: Vec::new(),
        }
    }
}

/// Appends the outline entry of `node` under `parent`.
pub fn push(
    result: &mut Vec<Symbol>,
    node: Node<'_>,
    depth: usize,
    entry: Entry,
    parent: Option<usize>,
) -> usize {
    let Entry {
        label,
        name,
        aliases,
    } = entry;
    let parent = parent.map(|index| {
        let parent = &result[index];
        (parent.qualified.as_str(), parent.qualified_spans.as_slice())
    });
    let (qualified, qualified_spans) = super::qualify(parent, &label, &[]);
    result.push(Symbol {
        preamble: false,
        start_byte: node.start_byte(),
        label_spans: Vec::new(),
        qualified_spans,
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

/// Deepest listed JSON nesting. Containers below it are summarised by one
/// marker entry so neither the walk nor the qualified names grow with the
/// input.
/// How deep a JSON outline nests before it elides the rest.
pub const JSON_MAX_DEPTH: usize = 256;

/// What the JSON walk needs to know about a node's kind.
#[derive(Clone, Copy, PartialEq, Eq)]
enum JsonKind {
    Other,
    Object,
    Array,
    Pair,
    String,
}

/// The grammar's kind ids and field ids the walk compares, resolved once
/// per outline so the walk never compares kind names.
struct JsonGrammar {
    kinds: Vec<JsonKind>,
    /// The tree has no ERROR or MISSING node, so a pair ends where its
    /// value ends: tree-sitter leaves a trailing comment outside the node.
    clean: bool,
    key: Option<NonZeroU16>,
    value: Option<NonZeroU16>,
}

impl JsonGrammar {
    fn new(root: Node<'_>) -> Self {
        let language = root.language();
        // By name, as `Node::kind` compares: every id with the name counts.
        let kinds = (0..language.node_kind_count())
            .map(|id| {
                let name = u16::try_from(id)
                    .ok()
                    .and_then(|id| language.node_kind_for_id(id));
                match name {
                    Some("object") => JsonKind::Object,
                    Some("array") => JsonKind::Array,
                    Some("pair") => JsonKind::Pair,
                    Some("string") => JsonKind::String,
                    _ => JsonKind::Other,
                }
            })
            .collect();
        Self {
            kinds,
            clean: !root.has_error(),
            key: language.field_id_for_name("key"),
            value: language.field_id_for_name("value"),
        }
    }

    fn kind(&self, node: Node<'_>) -> JsonKind {
        self.kinds
            .get(usize::from(node.kind_id()))
            .copied()
            .unwrap_or(JsonKind::Other)
    }

    /// Whether the pair `pair` may hold a value whose last byte is one of
    /// `ends`: an object or array value ends with its bracket and a string
    /// with its quote. In a clean tree the pair's last byte answers this
    /// without stepping into the pair; otherwise every pair may.
    fn may_end_with(&self, pair: Node<'_>, source: &[u8], ends: &[u8]) -> bool {
        !self.clean
            || pair
                .end_byte()
                .checked_sub(1)
                .and_then(|last| source.get(last))
                .is_some_and(|byte| ends.contains(byte))
    }

    fn container(&self, node: Node<'_>) -> bool {
        matches!(self.kind(node), JsonKind::Object | JsonKind::Array)
    }

    /// The first key and first value child of the pair under `cursor`, as
    /// `child_by_field_name` finds them; the cursor ends where it started.
    fn pair_fields<'t>(&self, cursor: &mut TreeCursor<'t>) -> (Option<Node<'t>>, Option<Node<'t>>) {
        let (mut key, mut value) = (None, None);
        if !cursor.goto_first_child() {
            return (key, value);
        }
        loop {
            if let Some(field) = cursor.field_id() {
                if key.is_none() && Some(field) == self.key {
                    key = Some(cursor.node());
                } else if value.is_none() && Some(field) == self.value {
                    value = Some(cursor.node());
                }
            }
            if (key.is_some() && value.is_some()) || !cursor.goto_next_sibling() {
                break;
            }
        }
        cursor.goto_parent();
        (key, value)
    }

    /// The display name of the object under `cursor`: the string value of
    /// its first `name`, `label`, `id`, `title` or `key` member. The cursor
    /// ends where it started.
    fn object_name(&self, cursor: &mut TreeCursor<'_>, source: &[u8]) -> Option<String> {
        if !cursor.goto_first_child() {
            return None;
        }
        let mut name = None;
        loop {
            let node = cursor.node();
            if node.is_named()
                && self.kind(node) == JsonKind::Pair
                && self.may_end_with(node, source, b"\"")
                && let (Some(key), Some(value)) = self.pair_fields(cursor)
                && self.kind(value) == JsonKind::String
                && matches!(
                    &*json_string(key, source),
                    "name" | "label" | "id" | "title" | "key"
                )
            {
                name = Some(compact(&json_string(value, source)));
                break;
            }
            if !cursor.goto_next_sibling() {
                break;
            }
        }
        cursor.goto_parent();
        name
    }
}

/// A container being listed: its listed depth, the symbol its entries nest
/// under, how many named children of an array came before the cursor, and
/// how many steps up lead from its children back to the node the outer
/// container lists (one from an array element, two from a pair's value).
/// Frames live on the heap and hold no ancestry, so nesting depth costs no
/// thread stack.
struct JsonFrame {
    array: bool,
    depth: usize,
    parent: Option<usize>,
    position: usize,
    climb: u8,
}

/// An array element's position label, `[n]`, in one exact allocation.
fn array_position(number: usize) -> String {
    use std::fmt::Write;
    let digits = number.checked_ilog10().map_or(1, |log| log as usize + 1);
    let mut position = String::with_capacity(digits + 2);
    let _ = write!(position, "[{number}]");
    position
}

/// The entry for the child of `frame`'s container under `cursor`, when it
/// is listed, and the pair's value when the child is a member (an array
/// element is its own value). The cursor ends where it started.
fn json_item<'t>(
    grammar: &JsonGrammar,
    cursor: &mut TreeCursor<'t>,
    frame: &mut JsonFrame,
    source: &[u8],
) -> Option<(Entry, Option<Node<'t>>)> {
    let node = cursor.node();
    if !node.is_named() {
        return None;
    }
    if frame.array {
        let number = frame.position;
        frame.position += 1;
        // Only an object has members to name it: a pair is never an
        // array's child, not even in error recovery.
        let kind = grammar.kind(node);
        if !matches!(kind, JsonKind::Object | JsonKind::Array) {
            return None;
        }
        let position = array_position(number);
        let name = (kind == JsonKind::Object && frame.depth < JSON_MAX_DEPTH)
            .then(|| grammar.object_name(cursor, source))
            .flatten();
        let entry = match name {
            Some(name) => Entry {
                label: [position.as_str(), " ", name.as_str()].concat(),
                name,
                aliases: vec![position],
            },
            None => Entry::named(position),
        };
        return Some((entry, None));
    }
    if grammar.kind(node) != JsonKind::Pair || !grammar.may_end_with(node, source, b"}]") {
        return None;
    }
    let (Some(key), Some(value)) = grammar.pair_fields(cursor) else {
        return None;
    };
    if !grammar.container(value) {
        return None;
    }
    let label = compact(&json_string(key, source));
    Some((Entry::named(label), Some(value)))
}

/// Moves `cursor` from a node down to its child `child`; when that is not
/// among its children the cursor stays where it was.
fn down_to<'t>(cursor: &mut TreeCursor<'t>, child: Node<'t>) -> bool {
    if !cursor.goto_first_child() {
        return false;
    }
    loop {
        if cursor.node() == child {
            return true;
        }
        if !cursor.goto_next_sibling() {
            cursor.goto_parent();
            return false;
        }
    }
}

/// The outline of the JSON value under `cursor`, walked in one
/// pass of that cursor: an entry for each object member and array element
/// whose value is itself an object or array.
fn json_walk(
    grammar: &JsonGrammar,
    cursor: &mut TreeCursor<'_>,
    source: &[u8],
    emit: &mut impl FnMut(Node<'_>, usize, Entry, Option<usize>) -> usize,
) {
    let array = match grammar.kind(cursor.node()) {
        JsonKind::Object => false,
        JsonKind::Array => true,
        _ => return,
    };
    if !cursor.goto_first_child() {
        return;
    }
    let mut stack = vec![JsonFrame {
        array,
        depth: 0,
        parent: None,
        position: 0,
        climb: 0,
    }];
    let mut truncated = false;
    loop {
        // The cursor is on a child of the innermost container.
        let node = cursor.node();
        let frame = stack.last_mut().expect("a container is open");
        let (depth, parent) = (frame.depth, frame.parent);
        if let Some((entry, value)) = json_item(grammar, cursor, frame, source) {
            if depth >= JSON_MAX_DEPTH {
                // One marker for the whole file, in place of everything deeper.
                if !truncated {
                    truncated = true;
                    let entry =
                        Entry::named(format!("… nesting beyond {JSON_MAX_DEPTH} levels omitted"));
                    emit(node, depth, entry, parent);
                }
            } else {
                let index = emit(node, depth, entry, parent);
                // The container to list next, with the cursor on it.
                let (container, climb) = match value {
                    None => (Some(node), 1),
                    Some(value) => (down_to(cursor, value).then_some(value), 2),
                };
                if let Some(container) = container {
                    if cursor.goto_first_child() {
                        stack.push(JsonFrame {
                            array: grammar.kind(container) == JsonKind::Array,
                            depth: depth + 1,
                            parent: Some(index),
                            position: 0,
                            climb,
                        });
                        continue;
                    }
                    // A container without children: back to `node`.
                    if climb == 2 {
                        cursor.goto_parent();
                    }
                }
            }
        }
        // Next child, closing every container that has no more.
        while !cursor.goto_next_sibling() {
            let Some(frame) = stack.pop() else {
                return;
            };
            if stack.is_empty() {
                return;
            }
            for _ in 0..frame.climb {
                cursor.goto_parent();
            }
        }
    }
}

pub fn json(root: Node<'_>, source: &[u8]) -> Vec<Symbol> {
    let mut result = Vec::new();
    json_emit(root, source, |node, depth, entry, parent| {
        push(&mut result, node, depth, entry, parent)
    });
    result
}

/// The same JSON traversal with a caller-owned emission boundary.
pub(super) fn json_emit(
    root: Node<'_>,
    source: &[u8],
    mut emit: impl FnMut(Node<'_>, usize, Entry, Option<usize>) -> usize,
) {
    let grammar = JsonGrammar::new(root);
    let mut cursor = root.walk();
    if !cursor.goto_first_child() {
        return;
    }
    while !cursor.node().is_named() {
        if !cursor.goto_next_sibling() {
            return;
        }
    }
    json_walk(&grammar, &mut cursor, source, &mut emit);
}

fn toml_pair(
    node: Node<'_>,
    source: &[u8],
    depth: usize,
    parent: Option<usize>,
    result: &mut Vec<Symbol>,
) {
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

pub fn toml(root: Node<'_>, source: &[u8]) -> Vec<Symbol> {
    toml_scanning(root, source, || {})
}

/// The TOML outline, calling `parent_step` for each parent-key probe and
/// table registration: scaling tests count them, and the production walk
/// passes a zero-sized no-op.
pub fn toml_scanning(root: Node<'_>, source: &[u8], mut parent_step: impl FnMut()) -> Vec<Symbol> {
    let mut result = Vec::new();
    // Each table's key length, outline index and parent table's position.
    // Historical records retain the ancestor chains of earlier array elements.
    let mut tables: Vec<(usize, usize, Option<usize>)> = Vec::new();
    let mut latest = std::collections::HashMap::<Vec<String>, usize>::new();
    let mut cursor = root.walk();
    for node in root.named_children(&mut cursor) {
        if node.kind() == "pair" {
            toml_pair(node, source, 0, None, &mut result);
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
        let (depth, parent_index, own_name) =
            if let Some((prefix_length, index, _)) = parent.map(|position| &tables[position]) {
                (
                    result[*index].depth + 1,
                    Some(*index),
                    path[*prefix_length..].join("."),
                )
            } else {
                (0, None, path.join("."))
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
        if node.kind() == "table_array_element"
            && let Some(name) = table_name(node, source)
        {
            entry.label.push_str(&format!(" · {name}"));
            entry.aliases.push(name);
        }
        let index = push(&mut result, node, depth, entry, parent_index);
        // Only the enclosing chain grows: an earlier sibling element of the
        // same array table shares the key prefix but does not contain this one.
        let mut ancestor = parent;
        while let Some(position) = ancestor {
            let (_, parent_index, next) = &tables[position];
            result[*parent_index].end_line = result[*parent_index].end_line.max(end_line(node));
            ancestor = *next;
        }
        let mut child_cursor = node.walk();
        for pair in node
            .named_children(&mut child_cursor)
            .filter(|child| child.kind() == "pair")
        {
            toml_pair(pair, source, depth + 1, Some(index), &mut result);
        }
        parent_step();
        let length = path.len();
        latest.insert(path, tables.len());
        tables.push((length, index, parent));
    }
    result
}
