//! C1361's lexical branch-site ratchet. Counts overlap; none pays for another.
//! Patterns intentionally do not resolve aliases. Tighten ceilings with removals;
//! source moves transfer per-file ceilings without increasing global totals.
use crate::test_fixtures::{is_test_only_source, sources};
use regex::Regex;
use std::collections::BTreeMap;
use tree_sitter::{Node, Parser};
use tree_sitter_rust::LANGUAGE;

const METRICS: [&str; 8] = ["E", "V", "S", "Q", "B", "A", "N", "T"];
type Counts = [usize; 8];
// E: Buffer variants; V: Self variants inside impl Buffer; S: source_view fields;
// Q: five Option operations on S; B: Q plus bare if-let/match scrutinees;
// A/N: nav or navigation app/source_view fields outside navigation's module;
// T: Option<&[mut] [qualified]SourceView> in parameters and fields.
const CEILINGS: &[(&str, Counts)] = &[
    ("src/tui.rs", [0, 0, 33, 26, 29, 76, 33, 1]),
    ("src/tui/bootstrap.rs", [0, 0, 0, 0, 0, 2, 0, 0]),
    ("src/tui/cell_map.rs", [0, 0, 1, 1, 1, 0, 0, 0]),
    ("src/tui/commands.rs", [0, 0, 3, 2, 2, 14, 3, 0]),
    ("src/tui/cursor_dispatch.rs", [0, 0, 1, 1, 1, 1, 1, 0]),
    ("src/tui/document_view/shared.rs", [2, 0, 0, 0, 0, 0, 0, 0]),
    ("src/tui/entry_pointer.rs", [0, 0, 1, 1, 1, 6, 1, 0]),
    ("src/tui/entry_view.rs", [5, 0, 0, 0, 0, 10, 0, 0]),
    ("src/tui/fill_column.rs", [0, 0, 2, 1, 1, 8, 2, 0]),
    ("src/tui/frame_echo.rs", [0, 0, 1, 1, 1, 2, 1, 0]),
    ("src/tui/frame_present.rs", [0, 0, 4, 4, 4, 7, 4, 0]),
    ("src/tui/frame_state.rs", [0, 0, 5, 5, 5, 12, 5, 0]),
    ("src/tui/frontend.rs", [0, 0, 1, 1, 1, 1, 1, 0]),
    ("src/tui/input_orchestration.rs", [0, 0, 3, 2, 3, 12, 3, 0]),
    (
        "src/tui/interaction_diagnostics.rs",
        [0, 0, 1, 1, 1, 0, 1, 0],
    ),
    ("src/tui/line_wrap.rs", [0, 0, 0, 0, 0, 0, 0, 0]),
    ("src/tui/link_activation.rs", [0, 0, 2, 2, 2, 20, 2, 0]),
    ("src/tui/link_transaction.rs", [0, 0, 0, 0, 0, 2, 0, 0]),
    ("src/tui/mark_picker.rs", [0, 0, 2, 0, 2, 5, 2, 0]),
    ("src/tui/mark_ring.rs", [0, 0, 0, 0, 0, 0, 0, 2]),
    ("src/tui/message_log.rs", [0, 0, 1, 1, 1, 1, 1, 0]),
    ("src/tui/motion.rs", [0, 0, 1, 1, 1, 1, 1, 0]),
    ("src/tui/navigation.rs", [54, 13, 36, 15, 31, 0, 0, 0]),
    ("src/tui/navigation/readiness.rs", [0, 0, 1, 1, 1, 0, 0, 0]),
    ("src/tui/navigation/reload.rs", [13, 0, 6, 6, 6, 0, 0, 0]),
    ("src/tui/navigation/windows.rs", [21, 0, 5, 2, 3, 0, 0, 0]),
    ("src/tui/overlay.rs", [0, 0, 4, 2, 2, 5, 4, 0]),
    ("src/tui/pick_invocation.rs", [0, 0, 0, 0, 0, 7, 0, 0]),
    ("src/tui/preparation.rs", [0, 0, 2, 2, 2, 20, 2, 1]),
    ("src/tui/prepared_action.rs", [1, 0, 0, 0, 0, 0, 0, 0]),
    ("src/tui/preview.rs", [0, 0, 0, 0, 0, 3, 0, 0]),
    ("src/tui/selectable.rs", [0, 0, 0, 0, 0, 1, 0, 0]),
    ("src/tui/session_result.rs", [0, 0, 1, 1, 1, 1, 1, 0]),
    ("src/tui/source_view.rs", [2, 0, 0, 0, 0, 0, 0, 0]),
    ("src/tui/survey.rs", [0, 0, 5, 4, 4, 16, 5, 0]),
    ("src/tui/visibility_dispatch.rs", [0, 0, 4, 4, 4, 23, 4, 0]),
];

struct Patterns {
    counted: [Regex; 7],
}
impl Patterns {
    fn new() -> Self {
        Self {
            counted: [
                r"\bBuffer\s*::\s*(Document|Source)\b",
                r"\bSelf\s*::\s*(Document|Source)\b",
                r"\.\s*source_view\b",
                r"\.\s*source_view\s*\.\s*(is_some|is_none|as_ref|as_mut|take)\s*\(",
                r"\b(nav|navigation)\s*\.\s*app\b",
                r"\b(nav|navigation)\s*\.\s*source_view\b",
                r"\bOption\s*<\s*&\s*(?:'\w+\s*)?(?:mut\s+)?(?:\w+\s*::\s*)*SourceView\s*>",
            ]
            .map(|pattern| Regex::new(pattern).unwrap()),
        }
    }
}

#[derive(Debug)]
struct Site {
    metric: usize,
    line: usize,
    function: String,
}
struct Inventory {
    counts: Counts,
    sites: Vec<Site>,
}
fn ancestor<'a>(mut node: Node<'a>, kind: &str) -> Option<Node<'a>> {
    loop {
        if node.kind() == kind {
            return Some(node);
        }
        node = node.parent()?;
    }
}
fn erase(code: &mut [u8], node: Node<'_>) {
    for byte in &mut code[node.byte_range()] {
        if !matches!(*byte, b'\n' | b'\r') {
            *byte = b' ';
        }
    }
}
// Only a direct cfg(test) proves exclusion here. Complex predicates remain
// production conservatively; this guard does not evaluate cfg expressions.
fn test_only_attribute(node: Node<'_>, source: &str) -> bool {
    if node.kind() != "attribute_item" {
        return false;
    }
    let Some(attribute) = node.named_child(0) else {
        return false;
    };
    let Some(path) = attribute.named_child(0) else {
        return false;
    };
    if path.kind() != "identifier" || &source[path.byte_range()] != "cfg" {
        return false;
    }
    let Some(arguments) = attribute.child_by_field_name("arguments") else {
        return false;
    };
    arguments.named_child_count() == 1
        && arguments.named_child(0).is_some_and(|predicate| {
            predicate.kind() == "identifier" && &source[predicate.byte_range()] == "test"
        })
}
fn inventory(path: &str, source: &str, patterns: &Patterns) -> Inventory {
    let mut parser = Parser::new();
    parser.set_language(&LANGUAGE.into()).unwrap();
    let tree = parser.parse(source, None).unwrap();
    let mut code = source.as_bytes().to_vec();
    let mut pending = vec![tree.root_node()];
    let mut buffer_impls = Vec::new();
    let mut scrutinees = Vec::new();
    while let Some(node) = pending.pop() {
        if test_only_attribute(node, source) {
            erase(&mut code, node);
            let mut next = node.next_named_sibling();
            while let Some(item) = next {
                erase(&mut code, item);
                next = item.next_named_sibling();
                if !matches!(
                    item.kind(),
                    "attribute_item" | "line_comment" | "block_comment"
                ) {
                    break;
                }
            }
        }
        if matches!(
            node.kind(),
            "line_comment"
                | "block_comment"
                | "string_literal"
                | "raw_string_literal"
                | "char_literal"
        ) {
            erase(&mut code, node);
            continue;
        }
        if node.kind() == "impl_item"
            && node
                .child_by_field_name("type")
                .is_some_and(|ty| &source[ty.byte_range()] == "Buffer")
        {
            buffer_impls.push(node.byte_range());
        }
        if matches!(node.kind(), "let_condition" | "match_expression")
            && let Some(mut value) = node.child_by_field_name("value")
        {
            while value.kind() == "reference_expression" {
                let Some(inner) = value.child_by_field_name("value") else {
                    break;
                };
                value = inner;
            }
            if value.kind() == "field_expression"
                && value
                    .child_by_field_name("field")
                    .is_some_and(|field| &source[field.byte_range()] == "source_view")
            {
                scrutinees.push(value.byte_range());
            }
        }
        let mut cursor = node.walk();
        pending.extend(node.named_children(&mut cursor));
    }
    let code = String::from_utf8(code).unwrap();
    let mut result = Inventory {
        counts: [0; 8],
        sites: Vec::new(),
    };
    let owner = path == "src/tui/navigation.rs" || path.starts_with("src/tui/navigation/");
    let mut record = |metric, offset| {
        result.counts[metric] += 1;
        let node = tree
            .root_node()
            .descendant_for_byte_range(offset, offset + 1)
            .unwrap();
        let function = ancestor(node, "function_item")
            .and_then(|function| function.child_by_field_name("name"))
            .map_or("<item>", |name| &source[name.byte_range()]);
        result.sites.push(Site {
            metric,
            line: node.start_position().row + 1,
            function: function.to_owned(),
        });
    };
    for (index, pattern) in patterns.counted.iter().enumerate() {
        for found in pattern.find_iter(&code) {
            if index == 1
                && !buffer_impls
                    .iter()
                    .any(|range| range.contains(&found.start()))
            {
                continue;
            }
            if owner && matches!(index, 4 | 5) {
                continue;
            }
            if index == 6 {
                let node = tree
                    .root_node()
                    .descendant_for_byte_range(found.start(), found.end())
                    .unwrap();
                if ancestor(node, "parameter").is_none()
                    && ancestor(node, "field_declaration").is_none()
                {
                    continue;
                }
            }
            let metric = if index >= 4 { index + 1 } else { index };
            record(metric, found.start());
            if index == 3
                || index == 2
                    && scrutinees
                        .iter()
                        .any(|range| range.contains(&found.start()))
            {
                record(4, found.start());
            }
        }
    }
    result
}

fn excess(path: &str, actual: &Inventory, ceiling: Counts) -> Vec<String> {
    actual
        .counts
        .iter()
        .zip(ceiling)
        .enumerate()
        .filter(|(_, (count, limit))| **count > *limit)
        .map(|(metric, (count, limit))| {
            let sites: Vec<_> = actual
                .sites
                .iter()
                .filter(|site| site.metric == metric)
                .map(|site| format!("{}:{}", site.function, site.line))
                .collect();
            format!(
                "{path} {}: {count} > {limit}: {}",
                METRICS[metric],
                sites.join(", ")
            )
        })
        .collect()
}

#[cfg_attr(
    pere_embed_test_corpus,
    ignore = "source scans require the build checkout"
)]
#[test]
fn production_view_branch_counts_only_go_down() {
    let patterns = Patterns::new();
    let ceilings: BTreeMap<_, _> = CEILINGS.iter().copied().collect();
    let mut violations = Vec::new();
    for &(path, source) in sources() {
        if is_test_only_source(path) {
            continue;
        }
        let actual = inventory(path, source, &patterns);
        let ceiling = ceilings.get(path).copied().unwrap_or([0; 8]);
        violations.extend(excess(path, &actual, ceiling));
        for (metric, (count, limit)) in actual.counts.iter().zip(ceiling).enumerate() {
            if *count < limit {
                violations.push(format!(
                    "{path} {}: tighten stale ceiling {limit} to {count}",
                    METRICS[metric]
                ));
            }
        }
    }
    assert!(
        violations.is_empty(),
        "view branch ratchet:\n{}",
        violations.join("\n")
    );
}

#[path = "view_branches/tests.rs"]
mod tests;
