//! Shared tree-sitter declaration facts for project xref and source outlines.
//!
//! Modes supply query text and a language. The query owns only syntax facts;
//! this worker-side traversal owns parsing, cancellation, capture validation and
//! exact byte ranges. Queries use one `@name` and one `@definition.<kind>` per
//! pattern. `method` and `class`/`interface` normalize to existing xref kinds.

use crate::definition_rules::DefinitionKind;
use pere_runtime::worker::WorkerPermit;
use std::{
    ops::{ControlFlow, Range},
    sync::OnceLock,
};
use tree_sitter::{
    Language, ParseOptions, Parser, Query, QueryCursor, QueryCursorOptions, StreamingIterator,
};

/// A source larger than this is not parsed for its declarations.
pub const SOURCE_LIMIT: usize = 2 << 20;
const MATCHES_PER_CHECK: usize = 256;

/// `TagsGrammar` is the capability key of a mode's tags query
/// ([`pere_core::mode::MajorMode::get`]).
impl pere_core::capability::Capability for TagsGrammar {
    type Value = Self;
}

/// One mode's declaration query, compiled once for its supplied language.
pub struct TagsGrammar {
    source: &'static str,
    name_delimiters: &'static [(&'static str, &'static str)],
    compiled: OnceLock<Result<Query, String>>,
}

impl TagsGrammar {
    pub const fn new(source: &'static str) -> Self {
        Self::with_name_delimiters(source, &[])
    }

    /// Strip one pair of literal delimiters from a captured name. The
    /// returned range still points into the original source bytes.
    pub const fn with_name_delimiters(
        source: &'static str,
        name_delimiters: &'static [(&'static str, &'static str)],
    ) -> Self {
        Self {
            source,
            name_delimiters,
            compiled: OnceLock::new(),
        }
    }

    fn name_inside(&self, bytes: &[u8], captured: Range<usize>) -> Range<usize> {
        let Some(text) = bytes.get(captured.clone()) else {
            return captured;
        };
        for &(open, close) in self.name_delimiters {
            if text.len() >= open.len() + close.len()
                && text.starts_with(open.as_bytes())
                && text.ends_with(close.as_bytes())
            {
                return captured.start + open.len()..captured.end - close.len();
            }
        }
        captured
    }

    fn query(&self, language: &Language) -> Result<&Query, String> {
        self.compiled
            .get_or_init(|| {
                let query = Query::new(language, self.source).map_err(|error| error.to_string())?;
                for pattern in 0..query.pattern_count() {
                    if !query.general_predicates(pattern).is_empty()
                        || !query.property_predicates(pattern).is_empty()
                        || !query.property_settings(pattern).is_empty()
                    {
                        return Err(format!(
                            "unsupported tags query predicate in pattern {pattern}"
                        ));
                    }
                }
                for capture in query.capture_names() {
                    if *capture != "name"
                        && *capture != "name.dotted"
                        && *capture != "guard"
                        && kind(capture).is_none()
                    {
                        return Err(format!("unsupported tags query capture @{capture}"));
                    }
                }
                if !query.capture_names().contains(&"name")
                    && !query.capture_names().contains(&"name.dotted")
                {
                    return Err("tags query needs @name or @name.dotted".to_owned());
                }
                if !query
                    .capture_names()
                    .iter()
                    .any(|capture| kind(capture).is_some())
                {
                    return Err("tags query needs @definition.<kind>".to_owned());
                }
                Ok(query)
            })
            .as_ref()
            .map_err(Clone::clone)
    }
}

/// One declaration, with its complete syntax node and exact name in source bytes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Definition {
    pub bytes: Range<usize>,
    pub name: Range<usize>,
    pub kind: DefinitionKind,
}

fn kind(capture: &str) -> Option<DefinitionKind> {
    use DefinitionKind::*;
    Some(match capture.strip_prefix("definition.")? {
        "function" | "method" => Function,
        "theorem" => Theorem,
        "macro" => Macro,
        "class" | "interface" | "type" => Type,
        "variant" => Variant,
        "field" => Field,
        "variable" | "constant" => Variable,
        "module" => Module,
        "section" => Section,
        "label" => Label,
        "environment" => Environment,
        _ => return None,
    })
}

/// Skip comments and other extras without bypassing worker cancellation.
fn next_name_sibling<'tree>(
    mut node: tree_sitter::Node<'tree>,
    steps: &mut usize,
    permit: &WorkerPermit,
) -> Result<Option<tree_sitter::Node<'tree>>, String> {
    loop {
        let Some(next) = node.next_sibling() else {
            return Ok(None);
        };
        *steps += 1;
        if (*steps).is_multiple_of(MATCHES_PER_CHECK) {
            permit.check()?;
        }
        if !next.is_extra() {
            return Ok(Some(next));
        }
        node = next;
    }
}

/// Project a dotted declaration name from its query-proved first child. The
/// grammar exposes each subsequent component as a direct `.` and named-child
/// sibling pair. No text search or mode-specific name parser is involved.
fn dotted_terminal_name(
    mut node: tree_sitter::Node<'_>,
    permit: &WorkerPermit,
) -> Result<Range<usize>, String> {
    let mut steps = 0;
    while let Some(dot) = next_name_sibling(node, &mut steps, permit)? {
        if dot.kind() != "." || dot.is_named() {
            break;
        }
        let Some(next) = next_name_sibling(dot, &mut steps, permit)? else {
            break;
        };
        if !next.is_named() {
            break;
        }
        node = next;
    }
    Ok(node.byte_range())
}

/// Every declaration in a bounded source snapshot, for generic outline facts.
/// File I/O and mode selection remain with the caller's worker.
pub fn all_definitions(
    grammar: &TagsGrammar,
    language: &Language,
    source: &[u8],
    permit: &WorkerPermit,
) -> Result<Vec<Definition>, String> {
    collect(grammar, language, source, None, permit)
}

/// Declarations whose captured name is exactly `identifier`.
#[cfg(any(test, feature = "test-support"))]
pub fn definitions(
    grammar: &TagsGrammar,
    language: &Language,
    source: &[u8],
    identifier: &str,
    permit: &WorkerPermit,
) -> Result<Vec<Definition>, String> {
    if identifier.is_empty() {
        return Ok(Vec::new());
    }
    collect(
        grammar,
        language,
        source,
        Some(identifier.as_bytes()),
        permit,
    )
}

fn collect(
    grammar: &TagsGrammar,
    language: &Language,
    source: &[u8],
    wanted: Option<&[u8]>,
    permit: &WorkerPermit,
) -> Result<Vec<Definition>, String> {
    permit.check()?;
    if source.len() > SOURCE_LIMIT {
        return Err("tags source exceeds 2 MiB".to_owned());
    }
    let query = grammar.query(language)?;
    let mut parser = Parser::new();
    parser
        .set_language(language)
        .map_err(|error| error.to_string())?;
    let mut stop_parse = |_: &tree_sitter::ParseState| {
        if permit.cancelled()
            || permit
                .deadline()
                .is_some_and(|due| std::time::Instant::now() >= due)
        {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    };
    let tree = parser.parse_with_options(
        &mut |at, _| source.get(at..).unwrap_or_default(),
        None,
        Some(ParseOptions::new().progress_callback(&mut stop_parse)),
    );
    permit.check()?;
    let Some(tree) = tree else {
        return Err("tags parse stopped without a tree".to_owned());
    };

    let names = query.capture_names();
    let mut cursor = QueryCursor::new();
    cursor.set_match_limit(4096);
    let mut stop_query = |_: &tree_sitter::QueryCursorState| {
        if permit.cancelled()
            || permit
                .deadline()
                .is_some_and(|due| std::time::Instant::now() >= due)
        {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    };
    let mut matches = cursor.matches_with_options(
        query,
        tree.root_node(),
        source,
        QueryCursorOptions::new().progress_callback(&mut stop_query),
    );
    let mut found = Vec::new();
    let mut count = 0;
    while let Some(hit) = matches.next() {
        count += 1;
        if count % MATCHES_PER_CHECK == 0 {
            permit.check()?;
        }
        let mut name = None;
        let mut declaration = None;
        for capture in hit.captures {
            let label = names[capture.index as usize];
            if label == "name" || label == "name.dotted" {
                let range = if label == "name.dotted" {
                    dotted_terminal_name(capture.node, permit)?
                } else {
                    capture.node.byte_range()
                };
                if name.replace(range).is_some() {
                    return Err("tags query matched multiple @name captures".to_owned());
                }
            } else if let Some(kind) = kind(label) {
                let range = capture.node.byte_range();
                if declaration.replace((range, kind)).is_some() {
                    return Err("tags query matched multiple definitions".to_owned());
                }
            }
        }
        let (Some(name), Some((bytes, kind))) = (name, declaration) else {
            return Err("tags query match lacks name or definition".to_owned());
        };
        let name = grammar.name_inside(source, name);
        if name.start < bytes.start || name.end > bytes.end {
            return Err("tags query name lies outside definition".to_owned());
        }
        // An empty quoted/title capture is not a usable symbol, but it must
        // not suppress other declarations in the same source snapshot.
        if name.is_empty() {
            continue;
        }
        if wanted.is_none_or(|identifier| source.get(name.clone()) == Some(identifier)) {
            found.push(Definition { bytes, name, kind });
        }
    }
    drop(matches);
    permit.check()?;
    if cursor.did_exceed_match_limit() {
        return Err("tags query exceeded match limit".to_owned());
    }
    // A callable variable may match both the specific callable pattern and
    // the general variable pattern. Keep the more informative kind once.
    found.sort_by_key(|definition| {
        (
            definition.name.start,
            definition.name.end,
            definition.kind == DefinitionKind::Variable,
        )
    });
    found.dedup_by_key(|definition| definition.name.clone());
    Ok(found)
}
