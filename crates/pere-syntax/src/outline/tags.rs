//! Generic symbol outlines built from the mode's shared tags query facts.
//!
//! Queries identify declaration and name byte ranges; this module owns their
//! common hierarchy, labels, and line extents.

use super::{LabelRole, LabelSpan, Symbol, Symbols};
use crate::{
    definition_rules::DefinitionKind,
    line_index::SourceIndex,
    tags::{self, TagsGrammar},
};
use pere_core::mode::Grammar;
use pere_runtime::worker::WorkerPermit;
use std::ops::Range;

/// A mode's tags query paired with its tree-sitter grammar.
pub struct TagsOutline {
    grammar: &'static Grammar,
    tags: &'static TagsGrammar,
}

impl TagsOutline {
    pub const fn new(grammar: &'static Grammar, tags: &'static TagsGrammar) -> Self {
        Self { grammar, tags }
    }

    /// Prepare tags facts while the caller holds the worker capability.
    pub fn try_symbols(&self, source: &[u8], permit: &WorkerPermit) -> Result<Vec<Symbol>, String> {
        let definitions =
            tags::all_definitions(self.tags, &self.grammar.language(), source, permit)?;
        build_symbols(source, definitions, permit)
    }
}

impl Symbols for TagsOutline {
    fn requires_worker(&self) -> bool {
        true
    }

    fn symbols(&self, source: &[u8]) -> super::Outcome {
        let permit = WorkerPermit::current().ok_or("Outline requires a worker")?;
        self.try_symbols(source, &permit)
    }
}

fn kind_label(kind: DefinitionKind) -> &'static str {
    match kind {
        DefinitionKind::Function => "function",
        DefinitionKind::Theorem => "theorem",
        DefinitionKind::Macro => "macro",
        DefinitionKind::Type => "type",
        DefinitionKind::Variant => "variant",
        DefinitionKind::Field => "field",
        DefinitionKind::Variable => "variable",
        DefinitionKind::Module => "module",
        DefinitionKind::Section => "section",
        DefinitionKind::Label => "label",
        DefinitionKind::Environment => "environment",
    }
}

fn valid_range(range: &Range<usize>, len: usize) -> bool {
    range.start < range.end && range.end <= len
}

/// [`build_symbols`] for the application's tests.
#[cfg(feature = "test-support")]
pub fn build_symbols_for_tests(
    source: &[u8],
    definitions: Vec<tags::Definition>,
    permit: &WorkerPermit,
) -> Result<Vec<Symbol>, String> {
    build_symbols(source, definitions, permit)
}

/// Convert shared declarations into the outline model used by source views.
/// Equal declaration extents are siblings: C and similar grammars can expose
/// several declarators in one declaration. Crossing facts indicate a broken
/// tags query and fail the outline rather than hiding malformed hierarchy.
pub(crate) fn build_symbols(
    source: &[u8],
    mut definitions: Vec<tags::Definition>,
    permit: &WorkerPermit,
) -> Result<Vec<Symbol>, String> {
    permit.check()?;
    let source_index = SourceIndex::new(source);
    permit.check()?;
    definitions.retain(|definition| {
        valid_range(&definition.bytes, source.len())
            && valid_range(&definition.name, source.len())
            && definition.name.start >= definition.bytes.start
            && definition.name.end <= definition.bytes.end
            && std::str::from_utf8(&source[definition.name.clone()]).is_ok()
    });
    definitions.sort_by(|left, right| {
        left.bytes
            .start
            .cmp(&right.bytes.start)
            .then(right.bytes.end.cmp(&left.bytes.end))
            .then(left.name.start.cmp(&right.name.start))
            .then(left.name.end.cmp(&right.name.end))
    });

    let mut symbols = Vec::<Symbol>::with_capacity(definitions.len());
    let mut extents = Vec::<Range<usize>>::with_capacity(definitions.len());
    let mut parents = Vec::<usize>::with_capacity(definitions.len());

    for (index, definition) in definitions.into_iter().enumerate() {
        if index % 256 == 0 {
            permit.check()?;
        }
        while parents
            .last()
            .is_some_and(|parent| extents[*parent].end <= definition.bytes.start)
        {
            parents.pop();
        }

        let same_extent = parents
            .last()
            .is_some_and(|parent| extents[*parent] == definition.bytes);
        let parent = if same_extent {
            parents.get(parents.len().saturating_sub(2)).copied()
        } else {
            parents.last().copied()
        };
        let depth = parents.len().saturating_sub(usize::from(same_extent));

        if let Some(parent) = parents.last().filter(|_| !same_extent)
            && definition.bytes.end > extents[*parent].end
        {
            return Err(format!(
                "crossing tags declaration extent {:?} inside {:?}",
                definition.bytes, extents[*parent]
            ));
        }

        let name = std::str::from_utf8(&source[definition.name.clone()])
            .expect("valid name ranges were retained")
            .to_owned();
        let kind = kind_label(definition.kind);
        let label = format!("{kind} {name}");
        let label_spans = vec![
            LabelSpan {
                bytes: 0..kind.len(),
                role: LabelRole::Keyword,
            },
            LabelSpan {
                bytes: kind.len() + 1..label.len(),
                role: LabelRole::Name,
            },
        ];
        let parent = parent.map(|parent| {
            let ancestor = &symbols[parent];
            (
                ancestor.qualified.as_str(),
                ancestor.qualified_spans.as_slice(),
            )
        });
        let (qualified, qualified_spans) = super::qualify(parent, &label, &label_spans);
        symbols.push(Symbol {
            preamble: false,
            start_byte: definition.bytes.start,
            line: source_index.line(definition.bytes.start),
            end_line: source_index.end_line(definition.bytes.end),
            depth,
            label,
            qualified,
            label_spans,
            qualified_spans,
            name,
            aliases: Vec::new(),
            scope: None,
        });
        extents.push(definition.bytes.clone());
        if !same_extent {
            parents.push(extents.len() - 1);
        }
    }
    Ok(symbols)
}
