use super::super::{
    InlineSpan, InlineWorkspace, classified_line_spans, next_bracket_link, visible_source,
};
use crate::folds::Folds;
use orgize::SyntaxKind;

pub(in crate::render) fn scaling_line(kind: &str, count: usize) -> String {
    match kind {
        "recognized" => "[[file:a][one]] ".repeat(count),
        "recovered" => "@@html:[[file:a][one]]@@ ".repeat(count),
        "urls" => "=https://blocked.test= https://open.test *https://bold.test* ".repeat(count),
        "dollars" => "=$blocked$= [[file:$HOME]] ".repeat(count),
        _ => unreachable!(),
    }
}

fn reference_work(line: &str, kind: &str) -> usize {
    let parsed = visible_source(line, &Folds::new(), false);
    if kind == "recovered" {
        assert!(
            parsed.inline.is_empty(),
            "recovery control must lack parser links"
        );
    }
    let mut workspace = InlineWorkspace::default();
    let spans = classified_line_spans::<true>(line, 0, &parsed.inline, &mut workspace).unwrap();
    if matches!(kind, "recognized" | "recovered") {
        assert_eq!(
            spans
                .iter()
                .filter(|span| span.2 == SyntaxKind::LINK)
                .count(),
            line.matches("[[").count()
        );
    }
    if kind == "urls" {
        assert_eq!(
            spans
                .iter()
                .filter(|span| span.2 == SyntaxKind::LINK)
                .count(),
            line.matches("https://open.test").count() * 2
        );
    }
    assert!(
        spans
            .windows(2)
            .all(|pair| (pair[0].0, usize::MAX - pair[0].1) <= (pair[1].0, usize::MAX - pair[1].1))
    );
    workspace.work.visits
}

#[test]
fn inline_classification_span_visits_scale_linearly() {
    for kind in ["recognized", "recovered", "urls", "dollars"] {
        let small = reference_work(&scaling_line(kind, 32), kind);
        let large = reference_work(&scaling_line(kind, 64), kind);
        assert!(small > 0, "{kind}: counter did not observe spans");
        assert!(large <= small * 2 + 8, "{kind}: {small} -> {large}");
    }
}

#[test]
fn inline_classification_recognized_links_keep_the_input_slice() {
    let line = scaling_line("recognized", 32);
    let parsed = visible_source(&line, &Folds::new(), false);
    assert_eq!(parsed.inline.len(), 32);
    let mut workspace = InlineWorkspace::default();
    let result = classified_line_spans::<true>(&line, 0, &parsed.inline, &mut workspace).unwrap();
    assert!(std::ptr::eq(result, parsed.inline.as_slice()));
    assert_eq!(workspace.brackets.capacity(), 0);
    assert_eq!(workspace.output.capacity(), 0);
    assert_eq!(workspace.merged.capacity(), 0);
}

#[test]
fn inline_classification_recovery_preserves_overlap_and_literal_labels() {
    use super::super::{LITERAL_CODE, LITERAL_ESCAPED, LITERAL_TEXT};
    let line = "*[[file:a][label]] [[file:b][next]]*";
    let first = next_bracket_link(line, 0).unwrap();
    let second = next_bracket_link(line, first.1).unwrap();
    for kind in [LITERAL_CODE, LITERAL_ESCAPED, LITERAL_TEXT] {
        let literal = (line.find("label").unwrap(), first.1 - 2, kind);
        let spans = [(0, line.len(), SyntaxKind::BOLD), literal];
        let mut workspace = InlineWorkspace::default();
        let result = classified_line_spans::<true>(line, 0, &spans, &mut workspace).unwrap();
        assert_eq!(
            result,
            [
                (first.0, first.1, SyntaxKind::LINK),
                literal,
                (second.0, second.1, SyntaxKind::LINK)
            ]
        );
        // A literal crossing the label boundary must still block recovery.
        let crossing = [(literal.0 - 1, literal.1, kind)];
        let result = classified_line_spans::<true>(line, 0, &crossing, &mut workspace).unwrap();
        assert!(!result.contains(&(first.0, first.1, SyntaxKind::LINK)));
    }
    // Code that begins inside the label blocks the whole recovered link.
    let spans = [(line.find("label").unwrap(), first.1 - 2, SyntaxKind::CODE)];
    let mut workspace = InlineWorkspace::default();
    let result = classified_line_spans::<true>(line, 0, &spans, &mut workspace).unwrap();
    assert!(!result.contains(&(first.0, first.1, SyntaxKind::LINK)));
}

#[test]
fn inline_classification_url_boundaries_and_blocked_bracket_precedence() {
    use super::super::LITERAL_TEXT;
    let line = "https://one.test https://two.test";
    let first_end = line.find(' ').unwrap();
    let cases: &[(&[InlineSpan], usize)] = &[
        (&[], 2),
        (&[(0, first_end, SyntaxKind::BOLD)], 1),
        (&[(0, line.len(), SyntaxKind::BOLD)], 0),
        (&[(1, first_end - 1, SyntaxKind::CODE)], 1),
        (&[(1, first_end - 1, LITERAL_TEXT)], 2),
    ];
    for &(spans, links) in cases {
        let mut workspace = InlineWorkspace::default();
        let result = classified_line_spans::<true>(line, 0, spans, &mut workspace).unwrap();
        assert_eq!(
            result.iter().filter(|s| s.2 == SyntaxKind::LINK).count(),
            links,
            "{spans:?}"
        );
    }
    let line = "[[file:a][https://inside.test]] https://outside.test";
    let blocked = [(0, 2, SyntaxKind::CODE)];
    let mut workspace = InlineWorkspace::default();
    let result = classified_line_spans::<true>(line, 0, &blocked, &mut workspace).unwrap();
    let links: Vec<_> = result.iter().filter(|s| s.2 == SyntaxKind::LINK).collect();
    assert_eq!(links.len(), 1);
    assert_eq!(&line[links[0].0..links[0].1], "https://outside.test");
}

#[test]
fn inline_classification_math_keeps_phase_order_and_refusal_offset() {
    let line = "$x [[file:a][label]]$!";
    let mut workspace = InlineWorkspace::default();
    let result = classified_line_spans::<true>(line, 10, &[], &mut workspace).unwrap();
    assert_eq!(
        result[0],
        (10, 10 + line.len() - 1, SyntaxKind::LATEX_FRAGMENT)
    );
    assert_eq!(result[1].2, SyntaxKind::LINK);
    assert_eq!(
        classified_line_spans::<false>(line, 10, &[], &mut workspace),
        Err(10)
    );
    let line = "=$blocked$= [[file:a][$label$]] $x$!";
    let parsed = visible_source(line, &Folds::new(), false);
    assert_eq!(
        classified_line_spans::<false>(line, 0, &parsed.inline, &mut workspace),
        Err(line.rfind("$x$").unwrap())
    );
}

#[test]
fn inline_classification_retained_workspace_allocates_nothing() {
    let line = scaling_line("urls", 32) + &scaling_line("recovered", 32) + "$x$!";
    let parsed = visible_source(&line, &Folds::new(), false);
    let mut workspace = InlineWorkspace::default();
    for _ in 0..3 {
        classified_line_spans::<true>(&line, 0, &parsed.inline, &mut workspace).unwrap();
    }
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..16 {
            std::hint::black_box(
                classified_line_spans::<true>(&line, 0, &parsed.inline, &mut workspace).unwrap(),
            );
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn inline_classification_nested_emphasis_and_literal_labels_scale_linearly() {
    use super::super::LITERAL_TEXT;
    let mut visits = Vec::new();
    for count in [32, 64] {
        let line =
            "x ".to_owned() + &"https://open.test ".repeat(count) + &" tail".repeat(count + 1);
        let spans: Vec<_> = (0..count)
            .map(|n| (0, line.len() - n, SyntaxKind::BOLD))
            .collect();
        let mut workspace = InlineWorkspace::default();
        let result = classified_line_spans::<true>(&line, 0, &spans, &mut workspace).unwrap();
        assert_eq!(
            result
                .iter()
                .filter(|span| span.2 == SyntaxKind::LINK)
                .count(),
            count
        );
        visits.push(workspace.work.visits);
    }
    assert!(
        visits[1] <= visits[0] * 2 + 8,
        "nested emphasis: {visits:?}"
    );
    visits.clear();
    for count in [32, 64] {
        let line = "[[file:a][".to_owned() + &"x".repeat(count) + "]]";
        let spans: Vec<_> = (0..count).map(|n| (10 + n, 11 + n, LITERAL_TEXT)).collect();
        let mut workspace = InlineWorkspace::default();
        let result = classified_line_spans::<true>(&line, 0, &spans, &mut workspace).unwrap();
        assert_eq!(result.len(), count + 1);
        visits.push(workspace.work.visits);
    }
    assert!(visits[1] <= visits[0] * 2 + 8, "label literals: {visits:?}");
}
