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
        let spans = classified_line_spans(line.text, line.offset, &structure.inline[first..last]);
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
mod tests {
    use super::*;
    use crate::mode::ORG_MODE;

    fn repeated_fixture(rows: usize) -> (String, Range<usize>) {
        let mut source = String::from(
            "* H\n<<goal>>\n[[goal]] [[goal][described]]\n=[[goal]]= ~[[goal]]~\n\
             #+begin_src text\n[[goal]]\n#+end_src\n",
        );
        for _ in 0..rows {
            source.push_str("See [[goal]] again.\n");
        }
        let start = source.find("<<goal>>").unwrap() + 2;
        (source, start..start + "goal".len())
    }

    fn found(source: &str, marker: &str) -> Vec<String> {
        let document = OutlineDocument::from_source(&ORG_MODE, source, Path::new("/repo/test.org"));
        let name = source.find(marker).unwrap()
            + if marker.starts_with("<<") {
                2
            } else {
                "\\label{".len()
            };
        let end = name
            + if marker.starts_with("<<") {
                marker.len() - 4
            } else {
                marker.len() - "\\label{".len() - 1
            };
        backlinks(
            &document,
            name..end,
            Path::new("/repo/test.org"),
            &WorkerPermit::for_test(),
        )
        .unwrap()
        .into_iter()
        .map(|range| source[range].to_owned())
        .collect()
    }

    #[test]
    fn exact_anchor_links_skip_other_targets_and_literal_occurrences() {
        let source = "* H\n<<goal>> <<other>>\n[[goal]] [[#goal][here]] [[other]]\n\
                      =[[goal]]= ~[[goal]]~\n#+begin_src text\n[[goal]]\n#+end_src\n\
                      [[file:test.org::#goal][same file]]\n";
        assert_eq!(
            found(source, "<<goal>>"),
            ["goal", "#goal", "file:test.org::#goal"]
        );
    }

    #[test]
    fn backtick_wrapped_brackets_retain_the_renderers_link_fact() {
        // Org's backtick formatter deliberately leaves a bracket link live
        // inside backticks; =...= and ~...~ above are actual literal spans.
        let source = "* H\n<<goal>>\n`[[goal]]`\n";
        assert_eq!(found(source, "<<goal>>"), ["goal"]);
    }

    #[test]
    fn repeated_occurrences_resolve_each_distinct_target_once() {
        let mut source = String::new();
        for _ in 0..256 {
            source.push_str("[[goal]]\n");
        }
        source.push_str("<<goal>>\n");
        let mut resolved = HashMap::new();
        let mut calls = 0;
        let mut resolve = |_: &str| {
            calls += 1;
            true
        };
        for (start, _) in source.match_indices("[[goal]]") {
            assert!(resolves_to_anchor(
                &source,
                start + 2..start + 6,
                "goal",
                &mut resolved,
                &mut resolve,
            ));
        }
        assert_eq!(calls, 1);
        assert_eq!(resolved.len(), 1);
    }

    #[test]
    fn full_backlink_query_allocations_remain_bounded_for_repeated_targets() {
        let permit = WorkerPermit::for_test();
        let measured = |rows| {
            let (source, anchor) = repeated_fixture(rows);
            let path = Path::new("/repo/repeated.org");
            let document = OutlineDocument::from_source(&ORG_MODE, &source, path);
            // Warm parser and allocator initialization outside the count.
            assert_eq!(
                backlinks(&document, anchor.clone(), path, &permit)
                    .unwrap()
                    .len(),
                rows + 2
            );
            let (matches, allocations) = crate::alloc_count::count_allocations(|| {
                backlinks(&document, anchor, path, &permit).unwrap()
            });
            assert_eq!(matches.len(), rows + 2);
            allocations
        };
        let small = measured(32);
        let large = measured(64);
        assert!(
            small <= 810 && large <= 1331 && large <= small * 3 + 128,
            "backlink query allocations: 32 links {small}, 64 links {large}"
        );
    }

    /// Cold worker query cost, with the prepared document outside timed rounds.
    #[test]
    #[ignore]
    fn backlink_query_cost() {
        let rows = std::env::var("OV_BACKLINK_ROWS").map_or(512, |value| value.parse().unwrap());
        let rounds = std::env::var("OV_BACKLINK_ROUNDS").map_or(10, |value| value.parse().unwrap());
        let (source, anchor) = repeated_fixture(rows);
        let path = Path::new("/repo/repeated.org");
        let document = OutlineDocument::from_source(&ORG_MODE, &source, path);
        let permit = WorkerPermit::for_test();
        let start = std::time::Instant::now();
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..rounds {
                assert_eq!(
                    backlinks(&document, anchor.clone(), path, &permit)
                        .unwrap()
                        .len(),
                    rows + 2
                );
            }
        });
        println!(
            "backlinks {rows} repeated rows x {rounds}: {:.3} ms, {allocations} allocations",
            start.elapsed().as_secs_f64() * 1000.0
        );
    }

    #[test]
    fn equation_label_and_multiline_link_have_one_exact_target() {
        let source = "* Equation\n\\[x=1.\\label{eq:one}\\]\n\
                      [[eq:one][first\nsecond]] and [[#eq:one][third]]\n\
                      #+begin_example\n[[eq:one]]\n#+end_example\n";
        assert_eq!(found(source, "\\label{eq:one}"), ["eq:one", "#eq:one"]);
    }

    #[test]
    fn custom_id_precedes_hash_anchor_and_another_anchor_on_the_same_line() {
        let source = "* H\n:PROPERTIES:\n:CUSTOM_ID: goal\n:END:\n\
                      <<goal>> <<elsewhere>> [[#goal]] [[goal]] [[elsewhere]]\n";
        assert_eq!(found(source, "<<goal>>"), ["goal"]);
    }

    #[test]
    fn invalid_anchor_spans_are_not_link_authority() {
        let source = "* H\n<<goal>> [[goal]]\n";
        let document = OutlineDocument::org(source);
        let permit = WorkerPermit::for_test();
        assert!(backlinks(&document, 0..1, Path::new("test.org"), &permit).is_err());
        assert!(backlinks(&document, 999..1000, Path::new("test.org"), &permit).is_err());
    }
}
