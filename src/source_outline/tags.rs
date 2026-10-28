//! Generic symbol outlines built from the mode's shared tags query facts.
//!
//! Queries identify declaration and name byte ranges; this module owns their
//! common hierarchy, labels, and line extents.

use super::{LabelRole, LabelSpan, Symbol};
use crate::{
    mode::Symbols,
    worker::WorkerPermit,
    xref::{
        dumb_jump::rules::DefinitionKind,
        tags::{self, TagsGrammar},
        SourceIndex,
    },
};
use std::ops::Range;
use tree_sitter::Language;

/// A mode's tags query paired with its tree-sitter language.
pub(crate) struct TagsOutline {
    language: fn() -> Language,
    tags: &'static TagsGrammar,
}

impl TagsOutline {
    pub(crate) const fn new(language: fn() -> Language, tags: &'static TagsGrammar) -> Self {
        Self { language, tags }
    }

    /// Prepare tags facts while the caller holds the worker capability.
    pub(crate) fn try_symbols(
        &self,
        source: &[u8],
        permit: &WorkerPermit,
    ) -> Result<Vec<Symbol>, String> {
        let definitions = tags::all_definitions(self.tags, &(self.language)(), source, permit)?;
        build_symbols(source, definitions, permit)
    }
}

impl Symbols for TagsOutline {
    fn requires_worker(&self) -> bool {
        true
    }
    fn language(&self) -> Option<Language> {
        Some((self.language)())
    }

    fn symbols(&self, source: &[u8]) -> Vec<Symbol> {
        WorkerPermit::current()
            .and_then(|permit| self.try_symbols(source, &permit).ok())
            .unwrap_or_default()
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

/// Convert shared declarations into the outline model used by source views.
/// Equal declaration extents are siblings: C and similar grammars can expose
/// several declarators in one declaration. Crossing facts indicate a broken
/// tags query and fail the outline rather than hiding malformed hierarchy.
fn build_symbols(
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

        if let Some(parent) = parents.last().filter(|_| !same_extent) {
            if definition.bytes.end > extents[*parent].end {
                return Err(format!(
                    "crossing tags declaration extent {:?} inside {:?}",
                    definition.bytes, extents[*parent]
                ));
            }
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
        let (qualified, qualified_spans) = if let Some(parent) = parent {
            let ancestor = &symbols[parent];
            let shift = ancestor.qualified.len() + 3;
            let mut spans = ancestor
                .qualified_spans
                .iter()
                .map(|span| LabelSpan {
                    bytes: span.bytes.start..span.bytes.end,
                    role: span.role,
                })
                .collect::<Vec<_>>();
            spans.extend(label_spans.iter().map(|span| LabelSpan {
                bytes: span.bytes.start + shift..span.bytes.end + shift,
                role: span.role,
            }));
            (format!("{} / {label}", ancestor.qualified), spans)
        } else {
            (label.clone(), label_spans.clone())
        };
        symbols.push(Symbol {
            preamble: false,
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

#[cfg(test)]
mod tests;
