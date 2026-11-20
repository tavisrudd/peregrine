//! The language modes' outline walkers: the declaration outline of Rust,
//! Python, JavaScript, TypeScript and Go, the JSON, TOML and Emacs Lisp
//! outlines, and Rust's lexical nesting scan.

use pere_syntax::outline::{LabelRole, LabelSpan, Symbol, qualify};
use tree_sitter::Node;

pub mod data;
pub mod elisp;
pub mod nesting;

pub use data::{json as json_outline, toml as toml_outline};
pub use elisp::outline as elisp_outline;
pub use nesting::rust as rust_nesting;

/// The names one outline entry is addressed by.
#[derive(Default)]
struct Names {
    label: String,
    name: String,
    aliases: Vec<String>,
    scope: Option<String>,
}

/// `Foo<T>` → `Foo`, `crate::a::Foo` → `Foo`, `*Item` → `Item`,
/// `List[T]` → `List`.
fn bare_type(text: &str) -> String {
    let text = text.trim().trim_start_matches(['*', '&']).trim();
    let text = text.trim_prefix("mut ").trim();
    let base = text.split(['<', '[']).next().unwrap_or(text).trim();
    base.rsplit("::").next().unwrap_or(base).to_owned()
}

fn declaration(kind: &str) -> bool {
    matches!(
        kind,
        "function_item"
            | "function_signature_item"
            | "function_signature"
            | "struct_item"
            | "enum_item"
            | "union_item"
            | "trait_item"
            | "impl_item"
            | "mod_item"
            | "macro_definition"
            | "type_item"
            | "const_item"
            | "static_item"
            | "function_definition"
            | "class_definition"
            | "function_declaration"
            | "class_declaration"
            | "abstract_class_declaration"
            | "enum_declaration"
            | "internal_module"
            | "module"
            | "export_statement"
            | "method_definition"
            | "abstract_method_signature"
            | "generator_function_declaration"
            | "interface_declaration"
            | "type_alias_declaration"
            | "method_declaration"
            | "type_spec"
            | "type_alias"
            | "variable_declarator"
    )
}

fn compact_text(node: Node<'_>, source: &[u8]) -> Option<String> {
    let text = node.utf8_text(source).ok()?;
    Some(text.split_whitespace().collect::<Vec<_>>().join(" "))
}

fn rust_impl(node: Node<'_>, source: &[u8]) -> Option<Names> {
    let self_type = compact_text(node.child_by_field_name("type")?, source)?;
    let generics = node
        .child_by_field_name("type_parameters")
        .and_then(|params| compact_text(params, source))
        .unwrap_or_default();
    let bare = bare_type(&self_type);
    Some(
        if let Some(trait_node) = node.child_by_field_name("trait") {
            let trait_name = compact_text(trait_node, source)?;
            let negative = source.get(trait_node.start_byte().saturating_sub(1)) == Some(&b'!');
            let bang = if negative { "!" } else { "" };
            Names {
                label: format!("impl{generics} {bang}{trait_name} for {self_type}"),
                name: format!("{bang}{} for {bare}", bare_type(&trait_name)),
                aliases: vec![bare],
                scope: None,
            }
        } else {
            Names {
                label: format!("impl{generics} {self_type}"),
                name: bare,
                aliases: Vec::new(),
                scope: None,
            }
        },
    )
}

fn go_receiver(node: Node<'_>, source: &[u8]) -> Option<String> {
    let receiver = node.child_by_field_name("receiver")?;
    let mut cursor = receiver.walk();
    let parameter = receiver
        .named_children(&mut cursor)
        .find(|child| child.kind() == "parameter_declaration")?;
    let receiver_type = parameter.child_by_field_name("type")?;
    let name = bare_type(receiver_type.utf8_text(source).ok()?);
    (!name.is_empty()).then_some(name)
}

/// Whether `node` is inside a TypeScript `declare …` (an ambient context,
/// where a signature is all a function has).
fn is_ambient(node: Node<'_>) -> bool {
    std::iter::successors(node.parent(), Node::parent)
        .any(|ancestor| ancestor.kind() == "ambient_declaration")
}

fn names(node: Node<'_>, source: &[u8]) -> Option<Names> {
    if node.kind() == "variable_declarator" {
        let value = node.child_by_field_name("value")?;
        if !matches!(
            value.kind(),
            "arrow_function" | "function_expression" | "generator_function"
        ) {
            return None;
        }
    }
    if node.kind() == "impl_item" {
        return rust_impl(node, source);
    }
    if node.kind() == "export_statement" {
        // A named default export is indexed by its own declaration; only an
        // anonymous `export default …` needs an entry here.
        let text = node.utf8_text(source).ok()?;
        // `export default name;` re-exports something declared elsewhere.
        let reexport = node
            .child_by_field_name("value")
            .is_some_and(|value| matches!(value.kind(), "identifier" | "member_expression"));
        let anonymous = text.starts_with("export default")
            && !reexport
            && node
                .child_by_field_name("declaration")
                .and_then(|declaration| declaration.child_by_field_name("name"))
                .is_none();
        return anonymous.then(|| Names {
            label: "export default".to_owned(),
            name: "default".to_owned(),
            ..Names::default()
        });
    }
    let name = node
        .child_by_field_name("name")
        .or_else(|| node.child_by_field_name("type"))
        .or_else(|| node.child_by_field_name("declarator"))?;
    // An overload signature outside an ambient declaration sits beside its
    // implementation, which is the entry a path should find.
    if node.kind() == "function_signature" && !is_ambient(node) {
        return None;
    }
    let text = if name.kind() == "string" {
        // `declare module "foo"` is addressed as `foo`.
        let quoted = compact_text(name, source)?;
        quoted.trim_matches(['"', '\'']).to_owned()
    } else {
        compact_text(name, source)?
    };
    if text.is_empty() {
        return None;
    }
    let kind = match node.kind() {
        "function_item"
        | "function_signature_item"
        | "function_signature"
        | "function_definition"
        | "function_declaration"
        | "generator_function_declaration" => "fn",
        "method_definition" | "method_declaration" | "abstract_method_signature" => "method",
        "struct_item" => "struct",
        "enum_item" | "enum_declaration" => "enum",
        "union_item" => "union",
        "macro_definition" => "macro",
        "internal_module" | "module" => "namespace",
        "trait_item" => "trait",
        "mod_item" => "mod",
        "class_definition" | "class_declaration" | "abstract_class_declaration" => "class",
        "interface_declaration" => "interface",
        "type_item" | "type_alias_declaration" | "type_spec" | "type_alias" => "type",
        "variable_declarator" => "fn",
        "const_item" => "const",
        "static_item" => "static",
        other => other,
    };
    if node.kind() == "method_declaration"
        && let Some(receiver) = go_receiver(node, source)
    {
        return Some(Names {
            label: format!("{kind} ({receiver}) {text}"),
            name: text,
            aliases: Vec::new(),
            scope: Some(receiver),
        });
    }
    Some(Names {
        label: format!("{kind} {text}"),
        name: text,
        aliases: Vec::new(),
        scope: None,
    })
}

/// The declaration outline of the languages whose symbols are nested
/// declarations (Rust, Python, JavaScript, TypeScript, Go).
pub fn declarations(root: Node<'_>, source: &[u8]) -> Vec<Symbol> {
    declaration_labels(root, source, |_, _| Vec::new())
}

/// Rust mode supplies syntax roles from its declaration nodes once at parse time.
pub fn rust_declarations(root: Node<'_>, source: &[u8]) -> Vec<Symbol> {
    declaration_labels(root, source, rust_label_spans)
}

fn rust_label_spans(node: Node<'_>, label: &str) -> Vec<LabelSpan> {
    let keyword = match node.kind() {
        "function_item" | "function_signature_item" => "fn",
        "struct_item" => "struct",
        "enum_item" => "enum",
        "union_item" => "union",
        "trait_item" => "trait",
        "impl_item" => "impl",
        "mod_item" => "mod",
        "type_item" => "type",
        "const_item" => "const",
        "static_item" => "static",
        "macro_definition" => "macro",
        _ => return Vec::new(),
    };
    let mut spans = vec![LabelSpan {
        bytes: 0..keyword.len(),
        role: LabelRole::Keyword,
    }];
    let mut name_start = keyword.len();
    // The parser's impl formatter inserts this separator for trait impls.
    if node.kind() == "impl_item"
        && node.child_by_field_name("trait").is_some()
        && let Some(at) = label.rfind(" for ")
    {
        spans.push(LabelSpan {
            bytes: name_start..at + 1,
            role: LabelRole::Name,
        });
        spans.push(LabelSpan {
            bytes: at + 1..at + 4,
            role: LabelRole::Keyword,
        });
        name_start = at + 4;
    }
    spans.push(LabelSpan {
        bytes: name_start..label.len(),
        role: LabelRole::Name,
    });
    spans
}

fn declaration_labels(
    root: Node<'_>,
    source: &[u8],
    spans: impl Fn(Node<'_>, &str) -> Vec<LabelSpan>,
) -> Vec<Symbol> {
    let mut cursor = root.walk();
    let mut result = Vec::new();
    // The outline index of each enclosing declaration.
    let mut ancestors = Vec::<usize>::new();
    let mut parent_depths = Vec::new();
    let mut depth = 0usize;
    loop {
        let node = cursor.node();
        let label = declaration(node.kind())
            .then(|| names(node, source))
            .flatten();
        let child_depth = if label.is_some() { depth + 1 } else { depth };
        if let Some(Names {
            label,
            name,
            aliases,
            scope,
        }) = label
        {
            ancestors.truncate(depth);
            let label_spans = spans(node, &label);
            let parent = ancestors.last().map(|index| {
                let parent: &Symbol = &result[*index];
                (parent.qualified.as_str(), parent.qualified_spans.as_slice())
            });
            let (qualified, qualified_spans) = qualify(parent, &label, &label_spans);
            ancestors.push(result.len());
            result.push(Symbol {
                preamble: false,
                start_byte: node.start_byte(),
                line: node.start_position().row + 1,
                end_line: node.end_position().row + usize::from(node.end_position().column > 0),
                depth,
                label,
                label_spans,
                qualified_spans,
                qualified,
                name,
                aliases,
                scope,
            });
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
