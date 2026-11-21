use super::*;
use crate::faces;
use crate::mode::mode_for;
use crate::provenance::{self, Kind, Run};
use crate::render::tests::{assert_budget_prefix, joined_at, joined_with};
use crate::tui::highlight_excerpt;
use crate::worker::WorkerPermit;
use bat::assets::HighlightingAssets;
use std::{path::Path, ptr, sync::Arc};

const BLOCK: &str = "#+begin_src rust\nfn main() { let answer = \"forty-two\"; }\n#+end_src\n";

/// The foreground sequences of `row`, in order.
fn foregrounds(row: &str) -> Vec<&str> {
    row.match_indices("\x1b[38;2;")
        .map(|(at, _)| &row[at..at + row[at..].find('m').unwrap()])
        .collect()
}

fn content_row(color: bool) -> String {
    CodeBlock::new("src", "rust", Some("rust"), 60, color)
        .content(
            "fn main() { let answer = \"forty-two\"; }",
            color,
            None,
            None,
        )
        .remove(0)
}

/// The block's content row from the background cache, which highlights
/// on a pool thread.
fn cached_row() -> String {
    let mut cache = block_cache();
    wait_for_cached_rows(&mut cache, BLOCK);
    cache.line(BLOCK, 1).unwrap().to_owned()
}

fn wait_for_cached_rows(cache: &mut CodeHighlightCache, source: &str) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while cache.line(source, 1).is_none() || cache.waiting() {
        assert!(std::time::Instant::now() < deadline, "no highlighted rows");
        std::thread::yield_now();
    }
}

enum GateBoundary {
    Line,
    Final,
}

struct BlockGate {
    entered: std::sync::mpsc::Receiver<()>,
    release: std::sync::mpsc::Sender<()>,
    observation: std::sync::mpsc::Receiver<Option<bool>>,
}

impl BlockGate {
    fn attach(
        cache: &mut CodeHighlightCache,
        boundary: GateBoundary,
        observe: Option<Box<dyn FnOnce() -> bool + Send>>,
    ) -> Self {
        let (entered, arrival) = std::sync::mpsc::channel();
        let (release, held) = std::sync::mpsc::channel();
        let (observed, observation) = std::sync::mpsc::channel();
        let gate = Some(Box::new(move || {
            entered.send(()).unwrap();
            held.recv().unwrap();
            observed.send(observe.map(|observe| observe())).unwrap();
        }) as Box<dyn FnOnce() + Send>);
        match boundary {
            GateBoundary::Line => cache.line_gate = gate,
            GateBoundary::Final => cache.final_gate = gate,
        }
        Self {
            entered: arrival,
            release,
            observation,
        }
    }

    fn wait(&self) {
        self.entered.recv().unwrap();
    }

    fn release(self) -> Option<bool> {
        self.release.send(()).unwrap();
        self.observation.recv().unwrap()
    }
}

#[test]
fn delayed_block_rows_keep_the_captured_theme() {
    faces::activate(&[]);
    let mut expected = block_cache();
    wait_for_cached_rows(&mut expected, BLOCK);
    let expected = expected.rows.clone();

    let mut actual = block_cache();
    actual.line_gate = Some(Box::new(|| {
        let (file, problems) = crate::tui::theme::parse_faces_file(
            "[themes.b]\norg-block = { bg = \"#ff0000\" }\norg-block-border = { fg = \"#00ff00\" }\n",
        );
        assert!(problems.is_empty(), "{problems:?}");
        faces::activate(&[&file.themes["b"]]);
    }));
    actual.final_gate = Some(Box::new(|| {
        faces::activate(&[]);
    }));
    wait_for_cached_rows(&mut actual, BLOCK);
    assert_eq!(actual.rows, expected);
}

#[test]
fn block_producer_has_a_worker_permit_at_line_boundary() {
    let mut cache = block_cache();
    let gate = BlockGate::attach(
        &mut cache,
        GateBoundary::Line,
        Some(Box::new(|| {
            crate::worker::WorkerPermit::current().is_some()
        })),
    );
    cache.line(BLOCK, 1);
    gate.wait();
    assert_eq!(
        gate.release(),
        Some(true),
        "block producer has no WorkerPermit"
    );
}

fn block_cache() -> CodeHighlightCache {
    CodeHighlightCache::new(
        BLOCK,
        CodeBlockSpan {
            start_row: 0,
            end_row: 3,
            start_byte: 0,
            end_byte: BLOCK.len(),
            indent: 0,
        },
        60,
    )
}

fn settle(cache: &mut CodeHighlightCache) {
    cache.result.as_mut().unwrap().wait_ready();
    cache.poll();
}

#[test]
fn block_job_cancellation_discards_partial_rows_at_line_and_return() {
    for final_boundary in [false, true] {
        let mut cache = block_cache();
        let boundary = if final_boundary {
            GateBoundary::Final
        } else {
            GateBoundary::Line
        };
        let gate = BlockGate::attach(&mut cache, boundary, None);
        cache.line(BLOCK, 1);
        gate.wait();
        cache.result.as_ref().unwrap().cancel();
        gate.release();
        settle(&mut cache);
        assert!(cache.finished && !cache.waiting());
        assert!(cache.line(BLOCK, 1).is_none());
        assert_eq!(cache.rows.len(), 1);
    }
}

#[test]
fn dropping_block_job_cancels_its_gated_producer() {
    for incompatible_move in [false, true] {
        let mut cache = block_cache();
        let gate = BlockGate::attach(
            &mut cache,
            GateBoundary::Line,
            Some(Box::new(|| {
                crate::worker::WorkerPermit::current().unwrap().cancelled()
            })),
        );
        cache.line(BLOCK, 1);
        gate.wait();
        if incompatible_move {
            let mut span = cache.span;
            span.end_row += 1;
            assert!(cache.moved(span, 60).is_none());
        } else {
            drop(cache);
        }
        assert_eq!(gate.release(), Some(true));
    }
}

#[test]
fn block_job_failures_settle_without_coloured_rows() {
    for failure in 0..3 {
        let mut cache = block_cache();
        let reached = Arc::new(std::sync::atomic::AtomicBool::new(false));
        match failure {
            0 => {
                cache.expired = true;
                let reached = Arc::clone(&reached);
                cache.line_gate = Some(Box::new(move || {
                    reached.store(true, std::sync::atomic::Ordering::Relaxed);
                }));
            }
            1 => cache.line_gate = Some(Box::new(|| panic!("scripted highlight failure"))),
            _ => crate::worker::WorkerJob::<Vec<String>>::fail_next_start_for_test(),
        }
        cache.line(BLOCK, 1);
        if cache.waiting() {
            settle(&mut cache);
        }
        assert!(cache.finished && !cache.waiting());
        assert!(cache.line(BLOCK, 1).is_none());
        assert_eq!(cache.rows.len(), 1);
        if failure == 0 {
            assert!(!reached.load(std::sync::atomic::Ordering::Relaxed));
        }
    }
}

#[test]
fn block_job_moves_only_with_compatible_span_and_warm_poll_is_allocation_free() {
    let mut cache = block_cache();
    let gate = BlockGate::attach(&mut cache, GateBoundary::Line, None);
    cache.line(BLOCK, 1);
    gate.wait();
    let mut span = cache.span;
    span.start_row += 2;
    span.end_row += 2;
    let mut cache = cache.moved(span, 60).unwrap();
    gate.release();
    settle(&mut cache);
    assert!(cache.line(BLOCK, 1).unwrap().contains("main"));
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..20 {
            assert!(!cache.poll());
            assert!(cache.line(BLOCK, 1).is_some());
        }
    });
    assert_eq!(allocations, 0);
    let mut incompatible = span;
    incompatible.end_row += 1;
    assert!(cache.moved(incompatible, 60).is_none());
}

fn rendered_block_cache(
    source: &str,
    width: usize,
    budget: Option<usize>,
) -> (CodeHighlightCache, CodeBlockSpan) {
    use crate::document::literals::LiteralView;
    use crate::folds::Folds;
    use crate::render::{ParagraphLayout, RenderInput, RenderOutput, Renderer};
    let folds = Folds::new();
    let request = RenderInput {
        theme: crate::faces::current(),
        source,
        width,
        color: true,
        folded: &folds,
        show_drawers: false,
        highlight_source_blocks: false,
        layout: ParagraphLayout::for_mode(crate::mode::mode_for(std::path::Path::new("x.org"))),
        literals: LiteralView::NONE,
        todo: None,
        meta: None,
    };
    let mut output = RenderOutput::default();
    Renderer::default().render_with_budget(&request, &mut output, budget);
    let span = output.code_blocks[0];
    (CodeHighlightCache::new(source, span, width), span)
}

#[test]
fn bounded_rendered_block_cache_keeps_only_admitted_rows() {
    let source = format!(
        "#+begin_src rust\n{}#+end_src\n",
        "fn item() {}\n".repeat(40)
    );
    let (mut cache, span) = rendered_block_cache(&source, 54, Some(5));
    wait_for_cached_rows(&mut cache, &source);
    assert_eq!(cache.rows.len(), span.end_row - span.start_row);
    let (_, full_span) = rendered_block_cache(&source, 54, None);
    assert!(cache.moved(full_span, 54).is_none());
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
#[test]
fn code_block_result_rings_the_session_doorbell() {
    for speculative in [false, true] {
        let wake = crate::wake::UiWake::new().unwrap();
        let mut cache = block_cache();
        let gate = BlockGate::attach(&mut cache, GateBoundary::Line, None);
        cache.line_with_priority(BLOCK, 1, speculative);
        gate.wait();
        let before = wake.notifier.publications();
        gate.release();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while wake.notifier.publications() <= before
            || wake.notifier.worker_bits() & crate::wake::SOURCE_RESULTS == 0
        {
            assert!(std::time::Instant::now() < until);
            wake.poll(std::time::Duration::from_millis(10)).unwrap();
        }
        settle(&mut cache);
        assert!(cache.line(BLOCK, 1).unwrap().contains("main"));
    }
}

#[test]
fn framed_block_rows_classify_labels_tabs_unescape_and_highlight() {
    use crate::render::conversion::Conversion;
    for width in [54, 18, 8] {
        for color in [false, true] {
            for highlight in [false, true] {
                let opener = "#+begin_src rust";
                let mut block = CodeBlock::new("src", "rust", Some("rust"), width, highlight);
                let mut runs = Vec::new();
                let header =
                    block.border_mapped::<true>(true, color, Some((opener, 7)), &mut runs, None);
                assert!(Conversion::validates(&header, &runs, opener, 7));
                assert!(
                    runs.iter()
                        .any(|run| run.kind == Kind::Copied && run.source.start == 19)
                );
                for omitted in 0..runs.len() {
                    let mut incomplete = runs.clone();
                    incomplete.remove(omitted);
                    assert!(!Conversion::validates(&header, &incomplete, opener, 7));
                }
                for source in [",* copied", "fn main() {\tlet value = 1; }", ""] {
                    let rows =
                        block.content_mapped::<true>(source, color, None, (7, &mut runs), None);
                    let text = rows.concat();
                    assert!(
                        Conversion::validates(&text, &runs, source, 7),
                        "width={width}, color={color}, highlight={highlight}, source={source:?}"
                    );
                    assert!(
                        runs.iter()
                            .filter(|run| run.kind == Kind::Copied)
                            .all(|run| text.get(run.rendered.clone())
                                == source.get(run.source.start - 7..run.source.end - 7))
                    );
                    if !source.is_empty() {
                        assert!(
                            runs.iter().all(|run| {
                                run.kind != Kind::Copied || !run.rendered.is_empty()
                            }),
                            "transform placeholders cannot become blank-content anchors"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn framed_empty_content_proof_is_ordered_at_its_painted_boundary() {
    for color in [false, true] {
        let mut block = CodeBlock::new("example", "example", None, 18, false);
        let mut runs = Vec::new();
        let rows = block.content_mapped::<true>("", color, None, (23, &mut runs), None);
        let row = &rows[0];
        assert!(
            runs.windows(2)
                .all(|pair| pair[0].rendered.start <= pair[1].rendered.start
                    && pair[0].rendered.end <= pair[1].rendered.end)
        );
        let blank = runs
            .iter()
            .find(|run| run.kind == Kind::Copied && run.rendered.is_empty())
            .unwrap();
        assert_eq!(blank.source, 23..23);
        let prefix = if color {
            FRAME_BG.ansi.len() * 2 + FRAME_COLOR.ansi.len() + "│\x1b[0m ".len()
        } else {
            "│ ".len()
        };
        assert_eq!(blank.rendered, prefix..prefix);
        let mut composed = Vec::new();
        provenance::compose_classified(
            &mut composed,
            &[Run {
                kind: Kind::Copied,
                rendered: 5..5 + row.len(),
                source: 0..row.len(),
            }],
            &runs,
        );
        assert!(composed.iter().any(|run| run.kind == Kind::Copied
            && run.rendered == (5 + prefix..5 + prefix)
            && run.source == (23..23)));
    }
}

#[test]
fn warm_classified_frame_admission_has_no_allocations() {
    use crate::render::conversion::Conversion;
    let block = CodeBlock::new("example", "example", None, 54, false);
    let opener = "#+begin_example";
    let mut runs = Vec::new();
    let text = block.border_mapped::<true>(true, true, Some((opener, 0)), &mut runs, None);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..32 {
            assert!(Conversion::validates(&text, &runs, opener, 0));
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn block_recipe_replays_raw_source_oracle_across_widths() {
    use crate::render::conversion::{Facts, Layout};
    let facts = Arc::new(Facts::default());
    let mut joined = joined_with(Some(facts), 41, 0, true, false);
    for width in [100, 54, 18] {
        for color in [false, true] {
            let mut block = CodeBlock::new("src", "markdown", Some("markdown"), width, true);
            for source in [
                ",* 界 e\u{301} [[file:target][long label]]\tmore repeated words repeated words",
                "",
                "```rust",
                "let x = 1;\t// 界",
                "```",
            ] {
                let mut layout = Layout::default();
                let mut recipe_runs = Vec::new();
                let mut runs = Vec::new();
                let rows = block.content_mapped::<true>(
                    source,
                    color,
                    None,
                    (7, &mut runs),
                    Some((&mut joined, &mut layout, &mut recipe_runs)),
                );
                let text = rows.concat();
                assert!(crate::render::conversion::Conversion::validates(
                    &text, &runs, source, 7
                ));
                let mut replay = Vec::new();
                layout.positions_window(0..text.len(), &mut replay);
                let expected: Vec<_> = runs
                    .iter()
                    .filter(|run| run.kind.has_source())
                    .cloned()
                    .collect();
                assert_eq!(replay, expected, "width {width}, source {source:?}");
                let mut offset = 0;
                for row in &rows {
                    let mut row_replay = Vec::new();
                    assert!(layout.replay_window(offset..offset + row.len(), &mut row_replay));
                    let mut row_expected = Vec::new();
                    provenance::compose(
                        &mut row_expected,
                        &[provenance::Run {
                            kind: provenance::Kind::Copied,
                            rendered: offset..offset + row.len(),
                            source: offset..offset + row.len(),
                        }],
                        &runs,
                    );
                    row_expected.retain(|run| run.kind.has_source());
                    assert_eq!(row_replay, row_expected);
                    offset += row.len();
                }
                let mut absent = Vec::new();
                assert!(!layout.replay_window(text.len()..text.len() + 1, &mut absent));

                replay.clear();
                layout.positions_window(0..text.len(), &mut replay);
                let (_, allocations) = crate::alloc_count::count_allocations(|| {
                    for _ in 0..32 {
                        replay.clear();
                        layout.positions_window(0..text.len(), &mut replay);
                    }
                });
                assert_eq!(allocations, 0);
            }
        }
        for (opener, label) in [
            ("#+BEGIN_EXAMPLE qualifier", "example qualifier ⤷"),
            (
                "#+begin_src extraordinarily-long-language",
                "extraordinarily-long-language",
            ),
        ] {
            let block = CodeBlock::new("example", label, None, width, false);
            let mut layout = Layout::default();
            let mut recipe_runs = Vec::new();
            let mut runs = Vec::new();
            let text = block.border_mapped::<true>(
                true,
                false,
                Some((opener, 0)),
                &mut runs,
                Some((&mut joined, &mut layout, &mut recipe_runs)),
            );
            assert!(crate::render::conversion::Conversion::validates(
                &text, &runs, opener, 0
            ));
            let mut replay = Vec::new();
            layout.positions_window(0..text.len(), &mut replay);
            assert_eq!(
                replay,
                runs.into_iter()
                    .filter(|run| run.kind.has_source())
                    .collect::<Vec<_>>()
            );
        }
    }
}

#[test]
fn rejected_block_row_cannot_republish_its_placements() {
    use crate::render::conversion::Layout;
    let source = "\t界 [[file:target][label]]";
    let mut joined = joined_at(0);
    let mut block = CodeBlock::new("src", "text", None, 18, false);
    let mut layout = Layout::default();
    let mut recipe_runs = Vec::new();
    let checkpoint = layout.checkpoint();
    let mut runs = Vec::new();
    let text = block
        .content_mapped::<true>(
            source,
            false,
            None,
            (0, &mut runs),
            Some((&mut joined, &mut layout, &mut recipe_runs)),
        )
        .concat();
    runs.remove(0);
    assert!(!layout.publish_row::<false>(&text, &mut runs, 0..text.len(), 0, checkpoint, source));
    let mut replay = Vec::new();
    assert!(!layout.replay_window(0..text.len(), &mut replay));
    assert!(replay.is_empty());
    layout.positions_window(0..text.len(), &mut replay);
    assert!(replay.is_empty());
}

#[test]
fn truncated_header_requires_complete_label_authority() {
    use crate::render::conversion::Layout;
    use crate::render::tests::{HEADER_GLYPHS, assert_glyph_header};
    let mut cases: Vec<_> = HEADER_GLYPHS
        .into_iter()
        .map(|glyph| {
            let label = glyph.repeat(12);
            (format!("#+begin_src {label}"), label, Some(glyph))
        })
        .collect();
    cases.push((
        "#+begin_src rust".to_owned(),
        "rust unknown".to_owned(),
        None,
    ));
    for (opener, label, glyph) in cases {
        if let Some(glyph) = glyph {
            let source = format!("{opener}\nx\n#+end_src\n");
            let (mut cache, _) = rendered_block_cache(&source, 8, None);
            wait_for_cached_rows(&mut cache, &source);
            let header = pere_text::strip_ansi(cache.line(&source, 0).unwrap());
            assert_glyph_header(&header, glyph, &label);
        }
        let mut joined = joined_at(0);
        let block = CodeBlock::new("src", &label, None, 8, false);
        let mut layout = Layout::default();
        let mut recipe_runs = Vec::new();
        let mut runs = Vec::new();
        let text = block.border_mapped::<true>(
            true,
            false,
            Some((&opener, 0)),
            &mut runs,
            Some((&mut joined, &mut layout, &mut recipe_runs)),
        );
        assert!(crate::render::conversion::Conversion::validates(
            &text, &runs, &opener, 0
        ));
        let mut replay = Vec::new();
        if glyph.is_some() {
            layout.positions_window(0..text.len(), &mut replay);
            assert_eq!(
                replay,
                runs.into_iter()
                    .filter(|run| run.kind.has_source())
                    .collect::<Vec<_>>()
            );
        } else {
            assert!(!layout.replay_window(0..text.len(), &mut replay));
            assert!(replay.is_empty());
            layout.positions_window(0..text.len(), &mut replay);
            assert!(replay.is_empty());
        }
    }
}

#[test]
fn warm_block_recipe_construction_keeps_reference_allocation_ceiling() {
    use crate::render::conversion::Layout;
    let source = ",* 界 [[file:target][long label]]\twords words words words words words";
    let mut block = CodeBlock::new("src", "text", None, 18, false);
    let mut joined = joined_at(0);
    let mut layout = Layout::default();
    let mut recipe_runs = Vec::new();
    let mut runs = Vec::new();
    for _ in 0..2 {
        layout.clear();
        block.content_mapped::<true>(
            source,
            false,
            None,
            (0, &mut runs),
            Some((&mut joined, &mut layout, &mut recipe_runs)),
        );
        layout.clear();
        block.border_mapped::<true>(
            true,
            false,
            Some(("#+begin_src text", 0)),
            &mut runs,
            Some((&mut joined, &mut layout, &mut recipe_runs)),
        );
    }
    let (_, reference_allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..8 {
            block.content_mapped::<true>(source, false, None, (0, &mut runs), None);
            block.border_mapped::<true>(
                true,
                false,
                Some(("#+begin_src text", 0)),
                &mut runs,
                None,
            );
        }
    });
    let (_, recipe_allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..8 {
            layout.clear();
            block.content_mapped::<true>(
                source,
                false,
                None,
                (0, &mut runs),
                Some((&mut joined, &mut layout, &mut recipe_runs)),
            );
            layout.clear();
            block.border_mapped::<true>(
                true,
                false,
                Some(("#+begin_src text", 0)),
                &mut runs,
                Some((&mut joined, &mut layout, &mut recipe_runs)),
            );
        }
    });
    assert!(
        reference_allocations <= 240,
        "reference construction exceeded its existing allocation ceiling: {reference_allocations}"
    );
    assert_eq!(recipe_allocations, reference_allocations);
}

#[test]
fn block_leases_end_at_dispatch_and_bottom_chrome_has_its_own_row() {
    use crate::render::conversion::Layout;
    let mut block = CodeBlock::new("src", "text", None, 18, false);
    let mut joined = joined_at(0);
    let mut layout = Layout::default();
    let mut recipe_runs = Vec::new();
    let mut runs = Vec::new();
    block.content_mapped::<true>(
        "body",
        false,
        None,
        (0, &mut runs),
        Some((&mut joined, &mut layout, &mut recipe_runs)),
    );
    assert!(!joined.covers_window(
        &[Run {
            kind: Kind::Copied,
            rendered: 0..4,
            source: 0..4
        }],
        0..4
    ));
    assert!(recipe_runs.is_empty());
    layout.clear();
    let border = block.border_mapped::<true>(
        false,
        false,
        None,
        &mut runs,
        Some((&mut joined, &mut layout, &mut recipe_runs)),
    );
    let mut replay = Vec::new();
    assert!(layout.replay_window(0..border.len(), &mut replay));
    assert!(replay.is_empty());
}

#[test]
fn source_blocks_take_the_themes_syntax_colours_on_every_path() {
    let (file, problems) =
        crate::tui::theme::parse_faces_file("[themes.nord]\nsyntax-theme = \"Nord\"\n");
    assert!(problems.is_empty(), "{problems:?}");
    faces::activate(&[]);
    let default_row = content_row(true);
    let printed = || {
        let print = crate::render::render(BLOCK, 60, true);
        foregrounds(print.lines().nth(1).unwrap())
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    assert_eq!(printed(), foregrounds(&default_row));

    faces::activate(&[&file.themes["nord"]]);
    let nord_row = content_row(true);
    // The same text in other colours.
    assert_eq!(
        pere_text::strip_ansi(&nord_row),
        pere_text::strip_ansi(&default_row)
    );
    assert_ne!(foregrounds(&nord_row), foregrounds(&default_row));
    assert!(foregrounds(&nord_row).len() > 2, "{nord_row:?}");
    // --print renders the theme's colours...
    assert_eq!(printed(), foregrounds(&nord_row));
    // ...and so does the viewer's cache, whose worker thread does not
    // share this test thread's theme: the cache carries it.
    assert_eq!(cached_row(), nord_row);

    faces::activate(&[]);
    assert_eq!(content_row(true), default_row);
    assert_eq!(cached_row(), default_row);
}

const FENCED: &str = "#+begin_src markdown\n```rust\nfn main() {}\n```\n#+end_src\n";

/// The fence's content row of a render with `highlight_source_blocks`.
fn fence_row(highlight_source_blocks: bool) -> String {
    let rendered = crate::render::render_view_with_source_highlighting(
        FENCED,
        60,
        true,
        &crate::folds::Folds::new(),
        false,
        highlight_source_blocks,
        crate::render::ParagraphLayout {
            fill_column: 80,
            markdown: false,
            keywords: None,
            headings: Default::default(),
            decorations: Default::default(),
        },
        crate::document::literals::LiteralView::NONE,
        None,
    );
    rendered.text.lines().nth(2).unwrap().to_owned()
}

#[test]
fn fenced_highlighter_belongs_to_the_highlighting_path() {
    // The render on the UI thread draws blocks plain for the worker:
    // it must not build a highlighter for a fence inside one.
    let mut block = CodeBlock::new("src", "markdown", Some("markdown"), 60, false);
    block.content("```rust", true, None, None);
    assert!(block.fenced_highlighter.is_none());
    let row = block.content("fn main() {}", true, None, None).remove(0);
    // Only the two frame bars are coloured.
    assert_eq!(foregrounds(&row).len(), 2, "{row:?}");
    let plain = fence_row(false);
    assert_eq!(foregrounds(&plain).len(), 2, "{plain:?}");

    // The worker's rows colour the fence with the other blocks' colours.
    let span = CodeBlockSpan {
        start_row: 0,
        end_row: 5,
        start_byte: 0,
        end_byte: FENCED.len(),
        indent: 0,
    };
    let mut cache = CodeHighlightCache::new(FENCED, span, 60);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while cache.line(FENCED, 2).is_none() || cache.waiting() {
        assert!(std::time::Instant::now() < deadline, "no highlighted rows");
        std::thread::yield_now();
    }
    let coloured = cache.line(FENCED, 2).unwrap();
    let words = |row: &str| {
        pere_text::strip_ansi(row)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };
    assert_eq!(words(coloured), words(&plain));
    assert!(foregrounds(coloured).len() > 2, "{coloured:?}");
    // --print highlights in the render itself, through the same code.
    assert_eq!(foregrounds(&fence_row(true)), foregrounds(coloured));
}

#[test]
fn bounded_block_content_matches_full_row_prefix() {
    let source = "Unicode λ and a long source line ".repeat(100);
    for width in [100, 54] {
        let mut full = CodeBlock::new("example", "example", None, width, false);
        let mut full_runs = Vec::new();
        let expected = full.content_mapped::<true>(&source, true, None, (0, &mut full_runs), None);
        for limit in [1, 3] {
            let mut block = CodeBlock::new("example", "example", None, width, false);
            let mut runs = Vec::new();
            let actual = block.content_mapped_with_budget::<true>(
                &source,
                true,
                None,
                (0, &mut runs),
                None,
                Some(limit),
            );
            assert_budget_prefix(&actual, &expected, limit);
            let text = actual.concat();
            assert!(
                runs.iter()
                    .filter(|run| run.kind == provenance::Kind::Copied)
                    .all(|run| text.get(run.rendered.clone()) == source.get(run.source.clone()))
            );
        }
    }
}

#[test]
fn declared_bound_rejects_oversized_block_result() {
    let mut cache = block_cache();
    let border_cost =
        cache.rows.capacity() * std::mem::size_of::<String>() + cache.rows[0].capacity();
    cache.test_bound = Some(
        BLOCK.len() + border_cost + cache.rows[0].capacity() + 3 * std::mem::size_of::<String>(),
    );
    let entered = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let worker_entered = Arc::clone(&entered);
    cache.line_gate = Some(Box::new(move || {
        worker_entered.store(true, std::sync::atomic::Ordering::Release);
    }));
    cache.line(BLOCK, 1);
    if cache.waiting() {
        settle(&mut cache);
    }
    assert!(entered.load(std::sync::atomic::Ordering::Acquire));
    assert_eq!(
        cache.rows.len(),
        1,
        "over-budget output must retain plain fallback"
    );
}

#[test]
fn declared_bounds_cover_actual_source_and_row_capacities() {
    for (width, content) in [
        (300, "let x = 3; ".repeat(300)),
        (54, "let long = ".to_owned() + &"x".repeat(10000)),
        (54, "界e\u{301}\tlet x = 3; ".repeat(300)),
    ] {
        let source = format!("#+begin_src rust\n{content}\n#+end_src\n");
        let (mut cache, span) = rendered_block_cache(&source, width, None);
        let bound = CodeHighlightCache::declared_bound(span, width).unwrap();
        let original = cache.rows.capacity() * std::mem::size_of::<String>()
            + cache.rows.iter().map(String::capacity).sum::<usize>();
        wait_for_cached_rows(&mut cache, &source);
        let retained = cache.rows.capacity() * std::mem::size_of::<String>()
            + cache.rows.iter().map(String::capacity).sum::<usize>();
        let copied_source = source[span.start_byte..span.end_byte].to_owned();
        assert!(copied_source.capacity() + original + retained <= bound);
        assert!(cache.rows.len() <= span.end_row - span.start_row);
    }
}

#[test]
fn singular_blocks_colour_keywords_types_and_terms_as_the_source_view_does() {
    let row = CodeBlock::new("src", "singular", Some("singular"), 60, true)
        .content("proc f(ring r) { poly p = 3x2y; } // c", true, None, None)
        .remove(0);
    // The foreground and text of each styled run.
    let runs: Vec<(&str, &str)> = row
        .split("\x1b[")
        .skip(1)
        .filter_map(|run| run.split_once('m'))
        .filter(|(sgr, _)| sgr.starts_with("38;2;"))
        .collect();
    let colour_of = |text: &str| {
        runs.iter()
            .find(|(_, shown)| shown.trim() == text)
            .unwrap_or_else(|| panic!("no run {text:?} in {runs:?}"))
            .0
    };
    // Keyword, type and polynomial term each differ from a plain identifier
    // and from the comment, as in the source view.
    let plain = colour_of("r");
    for token in ["proc", "poly", "3x2y"] {
        assert_ne!(colour_of(token), plain, "{token}: {runs:?}");
    }
    assert_eq!(colour_of("ring"), colour_of("poly"), "{runs:?}");
    assert_ne!(colour_of("// c"), plain, "{runs:?}");
}

#[test]
fn document_and_source_use_the_same_default_syntax_theme() {
    let bat = HighlightingAssets::from_binary();
    let expected = bat.get_theme("Monokai Extended");
    assert_eq!(block_theme(None), expected);
    assert!(ptr::eq(block_theme(None), default_syntax_theme()));

    let text = "plain words";
    let path = Path::new("example.txt");
    let source = highlight_excerpt(
        text,
        path,
        None,
        mode_for(path),
        None,
        &WorkerPermit::for_test(),
    )
    .unwrap();
    assert_eq!(pere_text::strip_ansi(&source), text);
    let color = expected.settings.foreground.unwrap();
    let expected_fg = format!("\x1b[38;2;{};{};{}", color.r, color.g, color.b);
    assert_eq!(foregrounds(&source), [expected_fg]);
}
