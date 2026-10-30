//! Width-independent link occurrences for a selected prepared anchor.
//! The renderer's inline classification owns which bracket links are real;
//! presentation rows and folds do not decide this document-local query.

use super::{
    bracket_parts, bracket_target_range, classified_line_spans, visible_source_with_rules,
    ParagraphLayout,
};
use crate::document::OutlineDocument;
use crate::folds::Folds;
use crate::target_selection::{internal_link, InternalLink};
use crate::worker::WorkerPermit;
use orgize::SyntaxKind;
use std::{collections::HashMap, ops::Range, path::Path};

/// The parser's one uncancellable pass must have a finite input bound. The
/// checked occurrence walk below then polls the worker on every source line.
const MAX_BACKLINK_SOURCE: usize = 8 * 1024 * 1024;

/// Exact canonical target spans of links that resolve to this selected anchor.
/// The caller supplies the name span of a rendered `<<name>>` or `\label{name}`
/// sigil in `document`'s canonical prepared text. No window geometry is read.
pub(crate) fn backlinks(
    document: &OutlineDocument,
    anchor: Range<usize>,
    path: &Path,
    permit: &WorkerPermit,
) -> Result<Vec<Range<usize>>, String> {
    backlinks_classified(
        document,
        anchor,
        path,
        permit,
        &mut super::InlineWorkspace::default(),
    )
}

fn backlinks_classified(
    document: &OutlineDocument,
    anchor: Range<usize>,
    path: &Path,
    permit: &WorkerPermit,
    classification: &mut super::InlineWorkspace,
) -> Result<Vec<Range<usize>>, String> {
    permit.check()?;
    let whole = document.whole();
    let text = whole.text_view();
    let source: &str = &text;
    if source.len() > MAX_BACKLINK_SOURCE {
        return Err("Document is too large for anchor backlink lookup".to_owned());
    }
    let name = source
        .get(anchor.clone())
        .filter(|name| !name.is_empty())
        .ok_or_else(|| "Anchor has no valid prepared name".to_owned())?;
    if !is_anchor_name(source, &anchor) {
        return Err("Selected span is not a prepared anchor".to_owned());
    }
    let anchor_line = whole
        .facts()
        .source_line_offsets
        .partition_point(|start| *start <= anchor.start);
    let layout = ParagraphLayout::for_mode(whole.mode());
    let literals = whole.literals().view(0..source.len());
    let structure = visible_source_with_rules(
        source,
        &Folds::new(),
        true,
        layout.markup_rules(),
        literals,
        Some(whole.todo_keywords()),
    );
    permit.check()?;

    let mut matches = Vec::new();
    // One target spelling has one destination in this immutable snapshot.
    // In particular, resolving repeated links before an anchor near EOF must
    // not rescan the whole prepared document for every occurrence.
    let mut resolved = HashMap::<&str, bool>::new();
    let mut resolve = |target: &str| {
        matches!(
            internal_link(source, path, target),
            Ok(Some(InternalLink::Here(crate::navigation_target::InitialTarget::Jump(
                crate::navigation_target::JumpTarget::Line(line)
            )))) if line == anchor_line
        )
    };
    for line in crate::org_scan::lines(source) {
        permit.check()?;
        if matches!(line.kind, crate::org_scan::LineKind::BlockLine { kind }
            if ["src", "example", "export", "comment"].iter().any(|literal| kind.eq_ignore_ascii_case(literal)))
            || matches!(
                line.kind,
                crate::org_scan::LineKind::BlockBegin { .. }
                    | crate::org_scan::LineKind::BlockEnd { .. }
            )
        {
            continue;
        }
        let first = structure
            .inline
            .partition_point(|span| span.0 < line.offset);
        let last = structure
            .inline
            .partition_point(|span| span.0 < line.offset + line.text.len());
        let spans = classified_line_spans::<true>(
            line.text,
            line.offset,
            &structure.inline[first..last],
            classification,
        )
        .expect("reference math is recovered");
        for &(start, end, kind) in spans.iter() {
            if kind != SyntaxKind::LINK || end > line.offset + line.text.len() {
                continue;
            }
            let Some(target) = bracket_target(source, start..end) else {
                continue;
            };
            if resolves_to_anchor(source, target.clone(), name, &mut resolved, &mut resolve) {
                matches.push(target);
            }
        }
    }
    for &(start, end) in &structure.multiline_links {
        permit.check()?;
        if let Some(target) = bracket_target(source, start..end) {
            if resolves_to_anchor(source, target.clone(), name, &mut resolved, &mut resolve) {
                matches.push(target);
            }
        }
    }
    matches.sort_unstable_by_key(|range| (range.start, range.end));
    matches.dedup();
    permit.check()?;
    Ok(matches)
}

fn is_anchor_name(source: &str, name: &Range<usize>) -> bool {
    let org = name.start >= 2
        && source.get(name.start - 2..name.start) == Some("<<")
        && source.get(name.end..name.end.saturating_add(2)) == Some(">>")
        && (name.start == 2 || source.get(name.start - 3..name.start - 2) != Some("<"))
        && source.get(name.end + 2..name.end + 3) != Some(">");
    let label = name.start >= "\\label{".len()
        && source.get(name.start - "\\label{".len()..name.start) == Some("\\label{")
        && source.get(name.end..name.end + 1) == Some("}");
    org || label
}

fn bracket_target(source: &str, span: Range<usize>) -> Option<Range<usize>> {
    let link = source.get(span.start..span.end)?;
    let body = link.strip_prefix("[[")?.strip_suffix("]]")?;
    let target = bracket_parts(body).map_or(body, |(target, _)| target);
    let (start, end) = bracket_target_range(span.start, target);
    Some(start..end)
}

fn resolves_to_anchor<'a>(
    source: &'a str,
    target: Range<usize>,
    name: &str,
    resolved: &mut HashMap<&'a str, bool>,
    resolve: &mut impl FnMut(&str) -> bool,
) -> bool {
    let Some(text) = source.get(target) else {
        return false;
    };
    let local = text
        .strip_prefix("file:")
        .and_then(|text| text.split_once("::").map(|(_, search)| search))
        .unwrap_or(text);
    if local != name && local.strip_prefix('#') != Some(name) {
        return false;
    }
    *resolved.entry(text).or_insert_with(|| resolve(text))
}

#[cfg(test)]
mod tests;
