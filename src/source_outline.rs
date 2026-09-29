//! Imenu-style symbol outlines for source files. The parser runs once at open;
//! scrolling and highlighting never traverse a syntax tree.

use std::path::Path;
use tree_sitter::{Language, Node, Parser};

mod data;
mod elisp;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Symbol {
    pub(crate) line: usize,
    pub(crate) end_line: usize,
    pub(crate) depth: usize,
    pub(crate) label: String,
    pub(crate) qualified: String,
}

fn language(path: &Path) -> Option<Language> {
    match path.extension()?.to_str()? {
        "rs" => Some(tree_sitter_rust::LANGUAGE.into()),
        "py" => Some(tree_sitter_python::LANGUAGE.into()),
        "js" | "jsx" | "mjs" | "cjs" => Some(tree_sitter_javascript::LANGUAGE.into()),
        "ts" | "mts" | "cts" => Some(tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()),
        "tsx" => Some(tree_sitter_typescript::LANGUAGE_TSX.into()),
        "go" => Some(tree_sitter_go::LANGUAGE.into()),
        "json" | "jsonc" => Some(tree_sitter_json::LANGUAGE.into()),
        "toml" => Some(tree_sitter_toml_ng::LANGUAGE.into()),
        "el" => Some(tree_sitter_elisp::LANGUAGE.into()),
        _ => None,
    }
}

pub(crate) fn supports(path: &Path) -> bool {
    language(path).is_some()
}

fn declaration(kind: &str) -> bool {
    matches!(
        kind,
        "function_item"
            | "struct_item"
            | "enum_item"
            | "trait_item"
            | "impl_item"
            | "mod_item"
            | "type_item"
            | "const_item"
            | "static_item"
            | "function_definition"
            | "class_definition"
            | "async_function_definition"
            | "function_declaration"
            | "class_declaration"
            | "method_definition"
            | "generator_function_declaration"
            | "interface_declaration"
            | "type_alias_declaration"
            | "lexical_declaration"
            | "variable_declaration"
            | "method_declaration"
            | "type_declaration"
            | "type_spec"
            | "variable_declarator"
    )
}

fn label(node: Node<'_>, source: &[u8]) -> Option<String> {
    if node.kind() == "variable_declarator" {
        let value = node.child_by_field_name("value")?;
        if !matches!(
            value.kind(),
            "arrow_function" | "function_expression" | "generator_function"
        ) {
            return None;
        }
    }
    let name = node
        .child_by_field_name("name")
        .or_else(|| node.child_by_field_name("type"))
        .or_else(|| node.child_by_field_name("declarator"));
    let text = if let Some(name) = name {
        name.utf8_text(source).ok()?
    } else if node.kind() == "impl_item" {
        let start = node.start_byte();
        let end = node
            .child_by_field_name("body")
            .map_or(node.end_byte(), |body| body.start_byte());
        std::str::from_utf8(source.get(start..end)?).ok()?
    } else {
        return None;
    };
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let kind = match node.kind() {
        "function_item"
        | "function_definition"
        | "function_declaration"
        | "async_function_definition"
        | "generator_function_declaration" => "fn",
        "method_definition" | "method_declaration" => "method",
        "struct_item" => "struct",
        "enum_item" => "enum",
        "trait_item" => "trait",
        "impl_item" => "impl",
        "mod_item" => "mod",
        "class_definition" | "class_declaration" => "class",
        "interface_declaration" => "interface",
        "type_item" | "type_alias_declaration" | "type_declaration" => "type",
        "type_spec" => "type",
        "variable_declarator" => "fn",
        "const_item" => "const",
        "static_item" => "static",
        other => other,
    };
    if text.is_empty() {
        None
    } else if node.kind() == "impl_item" && text.starts_with("impl ") {
        Some(text)
    } else {
        Some(format!("{kind} {text}"))
    }
}

/// Parse the symbol outline. Labels are sanitized here once: JSON decoding
/// can turn the text `\u001b` into a real ESC byte even though the source
/// bytes were already sanitized.
pub(crate) fn parse(path: &Path, source: &[u8]) -> Vec<Symbol> {
    let mut symbols = parse_raw(path, source);
    for symbol in &mut symbols {
        sanitize_symbol_text(&mut symbol.label);
        sanitize_symbol_text(&mut symbol.qualified);
    }
    symbols
}

fn sanitize_symbol_text(text: &mut String) {
    if let std::borrow::Cow::Owned(safe) = crate::input_safety::sanitize_label(text) {
        *text = safe;
    }
}

fn parse_raw(path: &Path, source: &[u8]) -> Vec<Symbol> {
    let Some(language) = language(path) else {
        return Vec::new();
    };
    let mut parser = Parser::new();
    if parser.set_language(&language).is_err() {
        return Vec::new();
    }
    let Some(tree) = parser.parse(source, None) else {
        return Vec::new();
    };
    match path.extension().and_then(|extension| extension.to_str()) {
        Some("json" | "jsonc") => return data::json(tree.root_node(), source),
        Some("toml") => return data::toml(tree.root_node(), source),
        Some("el") => return elisp::outline(tree.root_node(), source),
        _ => {}
    }
    let mut result = Vec::new();
    let mut ancestors = Vec::<String>::new();
    let mut cursor = tree.walk();
    let mut parent_depths = Vec::new();
    let mut depth = 0usize;
    loop {
        let node = cursor.node();
        let label = declaration(node.kind())
            .then(|| label(node, source))
            .flatten();
        let child_depth = if label.is_some() { depth + 1 } else { depth };
        if let Some(label) = label {
            ancestors.truncate(depth);
            let qualified = if ancestors.is_empty() {
                label.clone()
            } else {
                format!("{} / {label}", ancestors.join(" / "))
            };
            result.push(Symbol {
                line: node.start_position().row + 1,
                end_line: node.end_position().row + usize::from(node.end_position().column > 0),
                depth,
                label: label.clone(),
                qualified,
            });
            ancestors.push(label);
        }
        if cursor.goto_first_child() {
            parent_depths.push(depth);
            depth = child_depth;
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return result;
            }
            depth = parent_depths
                .pop()
                .expect("cursor depth matches parent stack");
        }
    }
}

/// Resolve `symbol:module/type/function`, `heading:...`, or Org's `*name`
/// selector against the parsed declaration hierarchy. Plain file searches
/// remain text searches in the source viewer.
pub(crate) fn is_structural_target(search: &str) -> bool {
    search.starts_with("symbol:")
        || search.starts_with("heading:")
        || search.starts_with('*')
        || search.starts_with('#')
}

pub(crate) fn resolve_symbol(symbols: &[Symbol], search: &str) -> Result<Option<usize>, String> {
    let anchor = search.strip_prefix('#');
    let target = anchor.unwrap_or(search);
    let query = target
        .strip_prefix("symbol:")
        .or_else(|| target.strip_prefix("heading:"))
        .or_else(|| target.strip_prefix('*'))
        .or(anchor);
    let Some(query) = query else { return Ok(None) };
    let parts: Vec<_> = query
        .trim_start_matches('*')
        .split('/')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    if parts.is_empty() {
        return Err("source symbol target is empty".to_owned());
    }
    let mut found = None;
    for (index, symbol) in symbols.iter().enumerate() {
        let actual: Vec<_> = symbol.qualified.split(" / ").collect();
        if parts.len() > actual.len() {
            continue;
        }
        let suffix = &actual[actual.len() - parts.len()..];
        let matches = parts.iter().zip(suffix).all(|(wanted, actual)| {
            let name = actual.split_once(' ').map_or(*actual, |(_, name)| name);
            actual.eq_ignore_ascii_case(wanted) || name.eq_ignore_ascii_case(wanted)
        });
        if matches && found.replace(index).is_some() {
            return Err(format!(
                "source symbol {query:?} is ambiguous; include its parent path"
            ));
        }
    }
    found
        .map(Some)
        .ok_or_else(|| format!("source symbol {query:?} not found"))
}

pub(crate) fn resolve_target(symbols: &[Symbol], search: &str) -> Result<Option<usize>, String> {
    resolve_symbol(symbols, search).map(|index| index.map(|index| symbols[index].line))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rust_outline_preserves_hierarchy_and_lines() {
        let source = b"mod api {\n struct Item;\n impl Item {\n  fn go(&self) {}\n }\n}\n";
        let symbols = parse(Path::new("x.rs"), source);
        assert!(symbols
            .iter()
            .any(|s| s.line == 1 && s.label.contains("api")));
        assert!(symbols
            .iter()
            .any(|s| s.line == 2 && s.depth == 1 && s.label.contains("Item")));
        assert!(symbols
            .iter()
            .any(|s| s.line == 4 && s.depth >= 2 && s.label.contains("go")));
        assert!(
            symbols
                .iter()
                .any(|s| s.qualified.contains("api / impl Item / fn go")),
            "{symbols:?}"
        );
    }

    #[test]
    fn python_and_typescript_have_nested_methods() {
        for (path, source, method) in [
            (
                "x.py",
                "class Thing:\n    def run(self):\n        pass\n",
                "run",
            ),
            ("x.ts", "class Thing {\n  run() {}\n}\n", "run"),
        ] {
            let symbols = parse(Path::new(path), source.as_bytes());
            assert!(
                symbols
                    .iter()
                    .any(|s| s.line == 2 && s.depth > 0 && s.label.contains(method)),
                "{symbols:?}"
            );
        }
    }

    #[test]
    fn javascript_arrow_function_and_go_type_are_indexed() {
        let js = parse(Path::new("x.js"), b"const run = () => 1;\n");
        assert!(
            js.iter().any(|symbol| symbol.label.contains("fn run")),
            "{js:?}"
        );
        let go = parse(
            Path::new("x.go"),
            b"package main\ntype Item struct{}\nfunc (x Item) Run() {}\n",
        );
        assert!(
            go.iter().any(|symbol| symbol.label.contains("type Item")),
            "{go:?}"
        );
        assert!(
            go.iter().any(|symbol| symbol.label.contains("Run")),
            "{go:?}"
        );
    }

    #[test]
    fn structural_targets_use_hierarchy_and_reject_ambiguous_names() {
        let source = b"mod a { fn run() {} }\nmod b { fn run() {} }\n";
        let symbols = parse(Path::new("x.rs"), source);
        assert_eq!(resolve_target(&symbols, "symbol:a/run"), Ok(Some(1)));
        assert_eq!(resolve_target(&symbols, "*b/run"), Ok(Some(2)));
        assert_eq!(resolve_target(&symbols, "#b/run"), Ok(Some(2)));
        assert!(resolve_target(&symbols, "symbol:run")
            .unwrap_err()
            .contains("ambiguous"));
        assert_eq!(resolve_target(&symbols, "run"), Ok(None));
    }

    #[test]
    fn json_keys_with_escaped_controls_become_safe_labels() {
        let source = br#"{
  "\u001b]2;PWNED-TITLE\u0007k": {"inner": 1},
  "\u009b31mred": {"inner": 2},
  "tab\tcr\rbidi\u202e": {"inner": 3}
}
"#;
        let symbols = parse(Path::new("evil.json"), source);
        let labels: Vec<_> = symbols.iter().map(|symbol| symbol.label.as_str()).collect();
        assert!(labels.contains(&"?]2;PWNED-TITLE?k"), "{labels:?}");
        assert!(labels.contains(&"?31mred"), "{labels:?}");
        assert!(labels.contains(&"tab cr?bidi?"), "{labels:?}");
        for symbol in &symbols {
            for text in [&symbol.label, &symbol.qualified] {
                assert!(
                    !text.chars().any(|ch| ch.is_control() || ch == '\u{202E}'),
                    "{text:?}"
                );
            }
        }
    }

    #[test]
    fn json_outline_uses_container_paths_and_named_array_entries() {
        let source = br#"{
  "modules": [
    {"name": "datalog", "fixtures": {"main": {"hex": "abc"}},
     "calls": [{"label": "prepare", "input": "long scalar"}]}
  ]
}"#;
        let symbols = parse(Path::new("vectors.json"), source);
        let labels: Vec<_> = symbols.iter().map(|symbol| symbol.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "modules",
                "[0] datalog",
                "fixtures",
                "main",
                "calls",
                "[0] prepare"
            ]
        );
        assert_eq!(
            resolve_target(&symbols, "symbol:modules/datalog/calls/prepare"),
            Ok(Some(4))
        );
        assert_eq!(symbols[1].end_line, 4);
    }

    #[test]
    fn toml_outline_nests_tables_and_exposes_keys() {
        let source = b"title = \"demo\"\n[package]\nname = \"ov\"\n[package.metadata]\nmode = \"fast\"\n[[package.items]]\nname = \"first\"\nvalue = 2\n";
        let symbols = parse(Path::new("Cargo.toml"), source);
        let labels: Vec<_> = symbols.iter().map(|symbol| symbol.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "title",
                "table package",
                "name",
                "table metadata",
                "mode",
                "array items · first",
                "name",
                "value"
            ],
            "{symbols:?}"
        );
        assert_eq!(symbols[1].end_line, 8);
        assert_eq!(
            resolve_target(&symbols, "symbol:package/metadata/mode"),
            Ok(Some(5))
        );
    }

    #[test]
    fn toml_quoted_table_key_keeps_its_dot() {
        let symbols = parse(
            Path::new("settings.toml"),
            b"[\"host.name\"]\nvalue = 1\n[\"host.name\".child]\nactive = true\n",
        );
        assert_eq!(symbols[0].label, "table host.name");
        assert_eq!(symbols[2].label, "table child");
        assert_eq!(symbols[2].depth, 1);
    }

    #[test]
    fn elisp_outline_indexes_top_level_and_grouped_definitions() {
        let source = b"(defcustom ov-theme 'dark \"Theme.\")\n(progn\n  (defun ov-open (file) file)\n  (defvar ov-cache nil))\n(use-package consult :ensure t)\n";
        let symbols = parse(Path::new("ov.el"), source);
        let labels: Vec<_> = symbols.iter().map(|symbol| symbol.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "defcustom ov-theme",
                "defun ov-open",
                "defvar ov-cache",
                "use-package consult"
            ],
            "{symbols:?}"
        );
        assert_eq!(resolve_target(&symbols, "symbol:ov-open"), Ok(Some(3)));
    }
}
