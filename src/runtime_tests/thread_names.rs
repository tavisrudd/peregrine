//! Every thread the workspace starts is named `pere-…`.

/// Every background thread is named `pere-…`: production code starts
/// threads only through a named builder, `spawn_named`, `spawn_dedicated`
/// or `WorkerJob`.
/// Checks the source of every crate in the workspace: no bare
/// `thread::spawn`, no `spawn` imported bare, no scoped threads, and a
/// `.name(` between every `thread::Builder::new()` and its `.spawn(`.
#[cfg_attr(
    pere_embed_test_corpus,
    ignore = "source scans require the build checkout"
)]
#[test]
fn production_threads_are_all_named() {
    let mut names = Vec::new();
    for &(file, text) in crate::test_fixtures::sources() {
        if crate::test_fixtures::is_test_only_source(file) {
            continue;
        }
        let production = text
            .find("#[cfg(test)]\nmod tests")
            .map_or(text, |end| &text[..end]);
        for forbidden in ["thread::spawn(", "thread::scope(", ".scope(|"] {
            assert!(
                !production.contains(forbidden),
                "{file} starts a thread with {forbidden}"
            );
        }
        for line in production.lines().map(str::trim) {
            if line.starts_with("use ") && line.contains("thread") {
                assert!(!line.contains("spawn"), "{file} imports spawn: {line}");
            }
        }
        // A call `spawn(` that is neither a method, a path (`Job::spawn(`),
        // a definition nor one of the named helpers.
        for (start, _) in production.match_indices("spawn(") {
            let before = production[..start].chars().next_back();
            let bare =
                !matches!(before, Some('.' | ':' | '_')) && !production[..start].ends_with("fn ");
            assert!(!bare, "{file} calls a bare spawn( at byte {start}");
        }
        names.extend(
            named_thread_constructors(production).unwrap_or_else(|error| panic!("{file}: {error}")),
        );
    }
    assert!(names.len() > 5, "{names:?}");
}

fn named_thread_constructors(source: &str) -> Result<Vec<String>, String> {
    // Keep constructor paths inspectable. Imported Builder and renamed or
    // wildcard thread modules would conceal the path this guard checks.
    static IMPORTS: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?m)^\s*(?:pub(?:\([^)]*\))?\s+)?use\s+[^;]*;").unwrap()
    });
    static THREAD_ALIAS: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"\bthread\s+as\b").unwrap());
    for import in IMPORTS.find_iter(source) {
        let compact: String = import
            .as_str()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        let direct = compact.contains("thread::Builder")
            || compact.contains("thread::*")
            || THREAD_ALIAS.is_match(import.as_str());
        let grouped = compact.match_indices("thread::{").any(|(at, _)| {
            let rest = &compact[at + "thread::{".len()..];
            let group = &rest[..rest.find('}').unwrap_or(rest.len())];
            group.contains("Builder") || group.contains('*') || group.contains("selfas")
        });
        if direct || grouped {
            return Err("thread constructors must use the qualified thread::Builder path".into());
        }
    }
    // Reuse the workspace's Rust grammar instead of assigning every `.name`
    // token to the next textual `.spawn`. Only receiver-chain methods can
    // name a recognized thread constructor; argument expressions cannot.
    fn literal_name<'a>(source: &'a str, mut argument: tree_sitter::Node<'_>) -> Option<&'a str> {
        loop {
            match argument.kind() {
                "string_literal" | "raw_string_literal" => {
                    let text = &source[argument.byte_range()];
                    let first = text.find('"')?;
                    let last = text.rfind('"')?;
                    return text.get(first + 1..last);
                }
                "parenthesized_expression" | "index_expression" => {
                    argument = argument.named_child(0)?;
                }
                // Preserve the existing leading-literal prefix check for
                // owned names that concatenate a dynamic suffix.
                "binary_expression" => argument = argument.child_by_field_name("left")?,
                "call_expression" => {
                    let function = argument.child_by_field_name("function")?;
                    if function.kind() != "field_expression" {
                        return None;
                    }
                    argument = function.child_by_field_name("value")?;
                }
                _ => return None,
            }
        }
    }
    fn collect_name(source: &str, call: tree_sitter::Node<'_>, names: &mut Vec<String>) {
        if let Some(name) = call
            .child_by_field_name("arguments")
            .and_then(|arguments| arguments.named_child(0))
            .and_then(|argument| literal_name(source, argument))
        {
            names.push(name.to_owned());
        }
    }
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_rust::LANGUAGE.into())
        .unwrap();
    let tree = parser
        .parse(source, None)
        .ok_or("could not parse thread source")?;
    let mut names = Vec::new();
    let mut cursor = tree.walk();
    'walk: loop {
        let node = cursor.node();
        // Macro bodies are token trees, not call expressions. Reuse this
        // authority on their contents so macros cannot hide constructors.
        if node.kind() == "token_tree"
            && !node
                .parent()
                .is_some_and(|parent| parent.kind() == "token_tree")
        {
            names.extend(
                named_thread_constructors(&source[node.byte_range()]).map_err(|error| {
                    format!("macro token tree at byte {}: {error}", node.start_byte())
                })?,
            );
        }
        if node.kind() == "call_expression"
            && let Some(function) = node
                .child_by_field_name("function")
                .filter(|function| matches!(function.kind(), "identifier" | "scoped_identifier"))
        {
            let path: String = source[function.byte_range()]
                .chars()
                .filter(|ch| !ch.is_whitespace())
                .collect();
            if matches!(
                path.as_str(),
                "thread::Builder::new"
                    | "std::thread::Builder::new"
                    | "::std::thread::Builder::new"
            ) {
                let mut receiver = node;
                let mut named = false;
                loop {
                    while receiver
                        .parent()
                        .is_some_and(|parent| parent.kind() == "parenthesized_expression")
                    {
                        receiver = receiver.parent().unwrap();
                    }
                    let method = receiver
                        .parent()
                        .filter(|parent| parent.kind() == "field_expression")
                        .and_then(|field| {
                            field
                                .parent()
                                .filter(|call| call.kind() == "call_expression")
                                .map(|call| (field, call))
                        });
                    let Some((field, call)) = method else {
                        return Err(format!(
                            "thread builder without spawn at byte {}",
                            node.start_byte()
                        ));
                    };
                    let name = field.child_by_field_name("field").unwrap();
                    match &source[name.byte_range()] {
                        "name" => {
                            named = true;
                            collect_name(source, call, &mut names);
                        }
                        "spawn" => {
                            if !named {
                                return Err(format!(
                                    "unnamed thread builder at byte {}",
                                    node.start_byte()
                                ));
                            }
                            break;
                        }
                        _ => {}
                    }
                    receiver = call;
                }
            } else if matches!(
                path.rsplit("::").next(),
                Some("spawn_named" | "try_spawn_named" | "spawn_dedicated")
            ) {
                collect_name(source, node, &mut names);
            }
        }
        if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                break 'walk;
            }
        }
    }
    for name in &names {
        if !name.starts_with("pere-") {
            return Err(format!("thread name {name:?} must start with pere-"));
        }
    }
    Ok(names)
}

#[test]
fn thread_constructor_guard_distinguishes_other_builders_and_rejects_aliases() {
    for source in [
        "let regex = ParserBuilder::new().build();",
        "let regex = RegexBuilder::new().build();",
        "use crate::threadassertions;",
        "use std::{thread, regex::ParserBuilder};\nlet regex = ParserBuilder::new().build();",
        "thread::Builder::new().name(\"pere-fixture\".into()).spawn(|| {});",
        "std::thread::Builder::new().name(\"pere-fixture\".into()).spawn(|| {});",
    ] {
        assert!(named_thread_constructors(source).is_ok(), "{source}");
    }
    for source in [
        "thread::Builder::new().spawn(|| {});",
        "std::thread::Builder::new().spawn(|| {});",
        "use std::thread::Builder;\nBuilder::new().spawn(|| {});",
        "use std::thread::{\nself,\nBuilder as B\n};\nB::new().spawn(|| {});",
        "use std::thread as background;\nbackground::Builder::new().spawn(|| {});",
        "use std::thread::{self as background};",
        "use std::thread::*;\nBuilder::new().spawn(|| {});",
    ] {
        assert!(named_thread_constructors(source).is_err(), "{source}");
    }
}

#[test]
fn thread_name_guard_ignores_names_owned_by_other_builders() {
    for source in [
        r#"clap::Command::new("pere").name("pere peek");"#,
        r#"thread::Builder::new().name("pere-".to_owned() + suffix).spawn(|| {});"#,
        r#"assert!(clap::Command::new("pere").name("pere peek").valid());"#,
        r#"check!(thread::Builder::new().name("pere-macro".into()).spawn(|| {}));"#,
        r#"OtherBuilder::new().name("plain name").spawn(|| {});"#,
        r#"let text = ".name(\"not a thread\")";"#,
        r#"// .name("not a thread")
                thread::Builder::new().name("pere-fixture".into()).spawn(|| {});"#,
        r#"Command::new("pere").name("pere peek");
                std::thread::Builder::new().stack_size(4096)
                    .name("pere-fixture".to_owned()).spawn(|| {});"#,
        r#"thread::Builder::new()
                .name(make_name(Command::new("pere").name("pere peek")))
                .spawn(|| {});"#,
    ] {
        assert!(named_thread_constructors(source).is_ok(), "{source}");
    }
    let names = named_thread_constructors(
        r#"Command::new("pere").name("pere peek");
                thread::Builder::new().name("pere-thread".into()).spawn(|| {});
                crate::worker::spawn_named("pere-named", || {});
                try_spawn_named("pere-try", || {});
                spawn_dedicated("pere-dedicated", || {});"#,
    )
    .unwrap();
    assert_eq!(
        names,
        ["pere-thread", "pere-named", "pere-try", "pere-dedicated"]
    );
}

#[test]
fn thread_name_guard_rejects_unnamed_or_badly_named_threads() {
    for source in [
        r#"thread::Builder::new().name("ui".into()).spawn(|| {});"#,
        r#"thread::Builder::new().name("ui".to_owned() + suffix).spawn(|| {});"#,
        r#"thread::Builder::new().name("ui"[..].to_owned()).spawn(|| {});"#,
        r#"check!(thread::Builder::new().name("ui".into()).spawn(|| {}));"#,
        r#"check!(thread::Builder::new().spawn(|| {}));"#,
        r#"std::thread::Builder::new().name(r"ui".to_owned()).spawn(|| {});"#,
        r#"Command::new("pere").name("pere-pretend");
                thread::Builder::new().spawn(|| {});"#,
        r#"thread::Builder::new()
                .stack_size(Command::new("pere").name("pere-pretend").size())
                .spawn(|| {});"#,
        r#"thread::Builder::new().spawn(|| {
                Command::new("pere").name("pere-pretend");
            });"#,
        r#"spawn_named("ui", || {});"#,
        r#"crate::worker::spawn_dedicated("ui", || {});"#,
        r#"try_spawn_named("ui", || {});"#,
    ] {
        assert!(named_thread_constructors(source).is_err(), "{source}");
    }
}
