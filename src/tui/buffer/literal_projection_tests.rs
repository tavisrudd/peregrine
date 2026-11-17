use super::*;

#[test]
fn borrowed_literal_rows_lend_text_and_evidence_without_allocation() {
    let raw = "\t表e\u{301} words and more words\r\n";
    let styled = format!("\x1b[32m{raw}\x1b[0m");
    for width in [1, 54, 100] {
        let line = LiteralLine::project_with_source(&styled, width, raw, raw);
        assert!(line.row(line.rows.len()).is_none());
        let (_, count) = crate::alloc_count::count_allocations(|| {
            for _ in 0..64 {
                for part in 0..line.rows.len() {
                    let row = line.row(part).unwrap();
                    assert_eq!(row.text.as_ptr(), line.rows[part].text.as_ptr());
                    assert_eq!(row.positions.as_ptr(), line.rows[part].positions.as_ptr());
                    assert_eq!(
                        row.plain_canvas.as_ptr(),
                        line.rows[part].plain_canvas.as_ptr()
                    );
                    std::hint::black_box(row);
                }
            }
        });
        assert_eq!(count, 0);
    }
}

fn assert_same_literal(left: &LiteralLine, right: &LiteralLine) {
    assert_eq!(left.plain, right.plain);
    assert_eq!(left.source_ends, right.source_ends);
    assert_eq!(left.rows.len(), right.rows.len());
    for (left, right) in left.rows.iter().zip(&right.rows) {
        assert_eq!(left.text, right.text);
        assert_eq!(left.positions, right.positions);
        assert_eq!(left.columns, right.columns);
        assert_eq!(left.continued, right.continued);
        assert_eq!(left.indent, right.indent);
        assert_eq!(left.plain_bytes, right.plain_bytes);
        assert_eq!(left.characters, right.characters);
        assert_eq!(left.plain_canvas, right.plain_canvas);
    }
}

#[test]
fn reused_projection_preserves_source_proof_and_resets_cancelled_work() {
    let hidden = [3..10, 15..17];
    let cases = [
        ("", "", &[][..]),
        (
            "\t界e\u{301} 👩\u{200d}💻 words and more words",
            "\t界e\u{301} 👩\u{200d}💻 words and more words\r\n",
            &[][..],
        ),
        (
            "\x1b[31mabclabel end\x1b[0m",
            "abc[[url][label]] end\n",
            &hidden[..],
        ),
        ("unrelated", "source", &[][..]),
        ("\x1b[32m", "\n", &[][..]),
    ];
    for wrapped in [true, false] {
        for width in [1, 2, 7, 54, 100] {
            for options in [
                super::super::line_layout::WrapOptions::CHARACTER,
                super::super::line_layout::WrapOptions::default(),
            ] {
                let mut projector = LiteralProjector::new(width, options, wrapped);
                for (styled, raw, hidden) in cases {
                    let display = raw.trim_end_matches(['\r', '\n']);
                    let source = LiteralSource {
                        raw,
                        display,
                        hidden,
                    };
                    let expected = if wrapped {
                        LiteralLine::project_source_with_options_checked(
                            styled,
                            width,
                            source,
                            options,
                            || Ok(()),
                        )
                        .unwrap()
                    } else {
                        LiteralLine::project_source_for_slicing_checked(styled, source, || Ok(()))
                            .unwrap()
                    };
                    // Cancellation may leave glyphs and producer runs in
                    // scratch, but must never contaminate the next result.
                    let mut checks = 0;
                    assert!(
                        projector
                            .project_source_checked(styled, source, || {
                                checks += 1;
                                if checks >= 2 {
                                    Err("cancelled".to_owned())
                                } else {
                                    Ok(())
                                }
                            },)
                            .is_err()
                    );
                    let actual = projector
                        .project_source_checked(styled, source, || Ok(()))
                        .unwrap();
                    assert_same_literal(&actual, &expected);
                }
            }
        }
    }
}

#[test]
fn projection_workspace_reuses_preparation_allocations_across_lines() {
    let text = "    ordinary source words with stable wrapping and source proof";
    let source = LiteralSource::from((text, text));
    let options = super::super::line_layout::WrapOptions::default();
    let mut projector = LiteralProjector::new(54, options, true);
    let first = projector
        .project_source_checked(text, source, || Ok(()))
        .unwrap();
    let storage = (
        projector.scratch.measure.text.as_ptr(),
        projector.scratch.measure.glyphs.as_ptr(),
        projector.scratch.measure.opportunities.as_ptr(),
        projector.scratch.positions.as_ptr(),
    );
    for count in [32, 64] {
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..count {
                let line = projector
                    .project_source_checked(text, source, || Ok(()))
                    .unwrap();
                std::hint::black_box(line);
            }
        });
        // Retained output still owns one plain line and two rows, each
        // with text, producer runs and a canvas map. Scratch adds no calls.
        assert!(allocations <= 9 * count, "{allocations} for {count} lines");
        let (_, cold) = crate::alloc_count::count_allocations(|| {
            let mut cold = LiteralProjector::new(54, options, true);
            for _ in 0..count {
                std::hint::black_box(
                    cold.project_source_checked(text, source, || Ok(()))
                        .unwrap(),
                );
            }
        });
        // Twelve initial scratch allocations (four are the row builders)
        // are independent of N; the remaining nine per line are retained-output debt, removed next.
        assert!(
            cold <= 9 * count + 12,
            "{cold} cold calls for {count} lines"
        );
    }
    assert_eq!(
        storage,
        (
            projector.scratch.measure.text.as_ptr(),
            projector.scratch.measure.glyphs.as_ptr(),
            projector.scratch.measure.opportunities.as_ptr(),
            projector.scratch.positions.as_ptr(),
        )
    );
    assert_eq!(first.plain, text);
}

fn word_project(text: &str, width: usize) -> LiteralLine {
    LiteralLine::project_with_options_checked(
        text,
        width,
        text,
        text,
        super::super::line_layout::WrapOptions::default(),
        || Ok(()),
    )
    .unwrap()
}

#[test]
fn word_wrapping_keeps_indentation_separate_from_source_proof() {
    let raw = "    alpha beta gamma delta epsilon";
    let line = word_project(raw, 16);
    let text: Vec<_> = line
        .rows
        .iter()
        .map(|row| pere_text::strip_ansi(&row.text))
        .collect();
    assert_eq!(text, ["    alpha beta ", "gamma ", "delta ", "epsilon"]);
    assert_eq!(
        line.rows.iter().map(|row| row.indent).collect::<Vec<_>>(),
        [0, 5, 5, 5]
    );
    let mut original = String::new();
    for row in &line.rows {
        original.push_str(&pere_text::strip_ansi(&row.text));
        assert!(row.indent + crate::render::visible_width(&row.text) <= 16);
        for run in &row.positions {
            if run.kind == crate::render::provenance::Kind::Copied {
                assert_eq!(
                    &pere_text::strip_ansi(&row.text)[run.rendered.clone()],
                    &raw[run.source.clone()]
                );
            }
        }
    }
    assert_eq!(original, raw);
    assert_eq!(line.rows[1].local_column(15), 5);
    assert_eq!(line.pulse_columns(1, "gamma", None), Some((5, 10)));
    assert_eq!(
        line.source_boundary(15, crate::document::Affinity::Before),
        Some(15)
    );
}

#[test]
fn replacement_break_strategy_keeps_source_and_glyph_authority() {
    struct SingleGlyph;
    impl super::super::line_layout::LineWrapper for SingleGlyph {
        fn break_at(
            &self,
            _: &str,
            _: &[super::super::line_layout::BreakOpportunity],
            first: usize,
            _: usize,
        ) -> usize {
            first + 1
        }
    }
    let text = "abcdefgh";
    let line = LiteralLine::project_with_wrapper_checked(
        text,
        4,
        (text, text),
        super::super::line_layout::WrapOptions::CHARACTER,
        &SingleGlyph,
        || Ok(()),
    )
    .unwrap();
    assert_eq!(
        line.rows
            .iter()
            .map(|row| pere_text::strip_ansi(&row.text))
            .collect::<Vec<_>>(),
        ["a", "b", "c", "d", "efgh"]
    );
    assert!(line.rows.iter().all(|row| !row.positions.is_empty()));
}

#[test]
fn wrapped_indentation_is_capped_and_long_words_make_progress() {
    for width in [0, 1, 2, 3, 8, 54] {
        let raw = "                abcdefghijklmnop界e\u{301}👩\u{200d}💻";
        let line = word_project(raw, width);
        if width == 54 {
            assert_eq!(
                line.rows
                    .iter()
                    .map(|row| pere_text::strip_ansi(&row.text))
                    .collect::<String>(),
                raw
            );
        }
        assert!(line.rows.len() <= raw.chars().count());
        assert!(line.rows.iter().all(|row| !row.positions.is_empty()));
        assert!(line.rows.iter().skip(1).all(|row| row.indent <= width / 3));
        assert!(!line.rows.last().unwrap().continued);
    }
}

#[test]
fn horizontal_slices_preserve_styles_unicode_tabs_and_proof() {
    use crate::{document::Affinity, render::provenance::Kind};
    let raw = format!("{}\t界e\u{301}tail\r\n", "0123456789".repeat(30));
    let styled = format!("\x1b[31m{}\x1b[0m", raw.trim_end_matches(['\r', '\n']));
    let line = LiteralLine::project_for_slicing_checked(&styled, &raw, &raw, || Ok(())).unwrap();
    assert_eq!(line.display_columns(), 311);
    assert!(
        line.slice_backing.is_none(),
        "buffer geometry keeps no glyph index"
    );
    for (from, width) in [
        (0, 10),
        (126, 10),
        (250, 54),
        (301, 14),
        (305, 6),
        (400, 10),
        (0, 0),
    ] {
        let row = line.slice_columns(from, width);
        assert!(row.indent + crate::render::visible_width(&row.text) <= width);
        let shown = pere_text::strip_ansi(&row.text);
        for run in &row.positions {
            assert!(raw.is_char_boundary(run.source.start));
            assert!(raw.is_char_boundary(run.source.end));
            if run.kind == Kind::Copied {
                assert_eq!(&shown[run.rendered.clone()], &raw[run.source.clone()]);
            }
        }
        if !shown.is_empty() {
            let mut canvas = super::super::canvas::Canvas::new(width, 1);
            canvas.text(0, row.indent, &row.text, width.saturating_sub(row.indent));
            let mut control = super::super::canvas::Canvas::new(1, 1);
            control.text(0, 0, "\x1b[31mx", 1);
            assert_eq!(canvas.row(0)[row.indent].fg, control.row(0)[0].fg);
        }
    }
    // Column305 is inside the wide glyph at304; skip its trailing half.
    let wide = line.slice_columns(305, 6);
    assert_eq!(wide.indent, 1);
    assert_eq!(wide.columns.start, 306);
    assert_eq!(pere_text::strip_ansi(&wide.text), "e\u{301}tail");
    assert_eq!(line.column_for_raw_byte(300, Affinity::Before), Some(300));
    assert_eq!(line.column_for_raw_byte(301, Affinity::After), Some(304));
    assert_eq!(
        line.column_for_raw_byte(raw.len(), Affinity::After),
        Some(311)
    );
    let final_row = line.slice_columns(304, 20);
    assert_eq!(final_row.positions.last().unwrap().kind, Kind::Hidden);
    assert_eq!(final_row.positions.last().unwrap().source.end, raw.len());
}

#[test]
fn horizontal_slices_replay_style_changes_across_chunk_boundaries() {
    let raw = format!("{}{}{}", "a".repeat(125), "b".repeat(130), "c".repeat(140));
    let styled = format!(
        "\x1b[38;2;11;22;33m{}\x1b[0m\x1b[1;38;2;44;55;66m{}\x1b[0m{}",
        "a".repeat(125),
        "b".repeat(130),
        "c".repeat(140)
    );
    let line = LiteralLine::project_for_slicing_checked(&styled, &raw, &raw, || Ok(())).unwrap();
    let mut reference = super::super::canvas::Canvas::new(raw.len(), 1);
    reference.text(0, 0, &styled, raw.len());
    for from in [0, 120, 126, 127, 128, 250, 253, 254, 255, 256, 380] {
        let row = line.slice_columns(from, 20);
        let mut actual = super::super::canvas::Canvas::new(20, 1);
        actual.text(0, 0, &row.text, 20);
        for (column, cell) in actual
            .row(0)
            .iter()
            .enumerate()
            .take(raw.len().saturating_sub(from).min(20))
        {
            let expected = &reference.row(0)[from + column];
            assert_eq!(cell.glyph, expected.glyph, "column {}", from + column);
            assert_eq!(cell.attrs, expected.attrs, "column {}", from + column);
            assert_eq!(
                actual.palette.rgb_of(cell.fg),
                reference.palette.rgb_of(expected.fg),
                "column {}",
                from + column
            );
        }
    }
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for byte in [0, 126, 127, 128, 254, 255, 256, 390] {
            assert_eq!(
                line.column_for_raw_byte(byte, crate::document::Affinity::Before),
                Some(byte)
            );
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn literal_positions_prove_wrapped_unicode_tabs_and_sanitized_controls() {
    use crate::render::provenance::Kind;
    let raw = "α界e\u{301}\t\u{80}\u{202e} tail\r";
    let display = pere_text::sanitize_text(std::borrow::Cow::Borrowed(raw));
    let styled = format!("\x1b[1m{display}\x1b[0m");
    for width in [1, 5, 54] {
        let line = LiteralLine::project_with_source(&styled, width, raw, &display);
        assert!(line.rows.iter().all(|row| !row.positions.is_empty()));
        for row in &line.rows {
            let plain = pere_text::strip_ansi(&row.text);
            for run in &row.positions {
                assert!(raw.is_char_boundary(run.source.start));
                assert!(raw.is_char_boundary(run.source.end));
                assert!(plain.is_char_boundary(run.rendered.start));
                assert!(plain.is_char_boundary(run.rendered.end));
                if run.kind == Kind::Copied {
                    assert_eq!(&plain[run.rendered.clone()], &raw[run.source.clone()]);
                }
            }
        }
        for ch in ['\t', '\u{80}', '\u{202e}', '\r'] {
            let byte = raw.find(ch).unwrap();
            assert!(
                line.rows
                    .iter()
                    .flat_map(|row| &row.positions)
                    .any(|run| run.kind == Kind::Replacement
                        && run.source == (byte..byte + ch.len_utf8()))
            );
        }
    }
    // Plain copied text coalesces into one run per output row, not per cell.
    let text = "ordinary literal words";
    let line = LiteralLine::project_with_source(text, 54, text, text);
    assert_eq!(line.rows[0].positions.len(), 1);
}

#[test]
fn literal_search_boundaries_choose_visible_runs_around_hidden_syntax_and_wraps() {
    use crate::document::Affinity;
    let hidden = LiteralLine {
        rows: vec![LiteralRow {
            text: "ab".to_owned(),
            positions: vec![
                crate::render::provenance::Run {
                    kind: crate::render::provenance::Kind::Copied,
                    rendered: 0..1,
                    source: 0..1,
                },
                crate::render::provenance::Run {
                    kind: crate::render::provenance::Kind::Hidden,
                    rendered: 1..1,
                    source: 1..3,
                },
                crate::render::provenance::Run {
                    kind: crate::render::provenance::Kind::Copied,
                    rendered: 1..2,
                    source: 3..4,
                },
            ],
            columns: 0..2,
            continued: false,
            indent: 0,
            plain_bytes: 0..2,
            characters: 0..2,
            plain_canvas: vec![
                PlainCanvasSpan {
                    plain: 0..1,
                    canvas: 0..1,
                },
                PlainCanvasSpan {
                    plain: 1..2,
                    canvas: 1..2,
                },
            ],
        }],
        plain: "ab".to_owned(),
        source_ends: vec![4],
        slice_backing: None,
    };
    assert_eq!(hidden.source_boundary(1, Affinity::After), Some(1));
    assert_eq!(hidden.source_boundary(1, Affinity::Before), Some(3));
    assert_eq!(hidden.source_boundary(2, Affinity::After), Some(4));

    let wrapped = LiteralLine::project_with_source("abcd", 2, "abcd\n", "abcd\n");
    assert_eq!(wrapped.source_boundary(2, Affinity::After), Some(2));
    assert_eq!(wrapped.source_boundary(2, Affinity::Before), Some(2));
    assert_eq!(wrapped.source_boundary(4, Affinity::After), Some(4));

    let unicode = LiteralLine::project_with_source("界e\u{301}", 3, "界e\u{301}\n", "界e\u{301}\n");
    assert_eq!(
        unicode.source_boundary("界e\u{301}".len(), Affinity::After),
        Some(6)
    );
}

#[test]
fn literal_canvas_spans_compress_tabs_and_follow_hidden_projection() {
    let tabbed = LiteralLine::project_with_source("\tfoo", 54, "\tfoo", "\tfoo");
    assert_eq!(tabbed.canvas_span_for_plain(4, 7), Some((1, 4)));
    assert_eq!(tabbed.rows[0].plain_canvas.len(), 2);

    let tabs = LiteralLine::project_with_source("\tfoo\tbar", 54, "\tfoo\tbar", "\tfoo\tbar");
    assert_eq!(tabs.canvas_span_for_plain(8, 11), Some((5, 8)));
    assert_eq!(tabs.rows[0].plain_canvas.len(), 2);

    let hidden = LiteralLine::project_with_source("ab", 54, "a**x**b", "ab");
    assert_eq!(hidden.canvas_span_for_plain(1, 2), Some((1, 2)));
}

#[test]
fn literal_evidence_refuses_transformed_labels_and_proves_blank_lines() {
    let raw = "[[file:other][label]]";
    let transformed = LiteralLine::project_with_source("label", 5, raw, raw);
    assert!(transformed.rows.iter().all(|row| row.positions.is_empty()));
    let fabricated = LiteralLine::project_with_source("other", 5, "words", "other");
    assert!(fabricated.rows.iter().all(|row| row.positions.is_empty()));
    let unproved = LiteralLine::project("ordinary", 5);
    assert!(unproved.rows.iter().all(|row| row.positions.is_empty()));
    let blank = LiteralLine::project_with_source("", 5, "\r\n", "\r\n");
    assert_eq!(blank.rows[0].positions[0].source, 0..0);
    assert_eq!(blank.rows[0].positions[0].rendered, 0..0);
}

#[test]
fn literal_hidden_source_preserves_copied_unicode_tabs_and_terminators() {
    use crate::{document::Affinity, render::provenance::Kind};
    let raw = "* prefix [[file:other][λ\t界]] suffix\r\n";
    let start = raw.find("[[").unwrap();
    let label = raw.find('λ').unwrap();
    let close = raw.find("]]").unwrap();
    let hidden = [start..label, close..close + 2];
    let source = LiteralSource {
        raw,
        display: raw,
        hidden: &hidden,
    };
    let shown = "* prefix λ\t界 suffix";
    for width in [100, 12] {
        let line = LiteralLine::project_source_with_options_checked(
            shown,
            width,
            source,
            super::super::line_layout::WrapOptions::CHARACTER,
            || Ok(()),
        )
        .unwrap();
        for byte in [0, label, label + "λ\t".len(), close + 2, raw.len() - 2] {
            assert!(
                line.row_for_raw_byte(byte, Affinity::Before).is_some(),
                "{width}: {byte}"
            );
        }
        assert!(
            line.rows[0]
                .positions
                .iter()
                .any(|run| run.kind == Kind::Copied && run.source.start == 0)
        );
        for row in &line.rows {
            let plain = pere_text::strip_ansi(&row.text);
            for run in row.positions.iter().filter(|run| run.kind == Kind::Copied) {
                assert_eq!(&plain[run.rendered.clone()], &raw[run.source.clone()]);
            }
        }
        assert!(
            line.rows
                .iter()
                .flat_map(|row| &row.positions)
                .any(|run| run.kind == Kind::Hidden && run.source == hidden[0])
        );
        assert_eq!(
            line.rows
                .last()
                .unwrap()
                .positions
                .last()
                .unwrap()
                .source
                .end,
            raw.len()
        );
    }
    let line = LiteralLine::project_source_for_slicing_checked(shown, source, || Ok(())).unwrap();
    let slice = line.slice_columns(0, 54);
    assert!(
        slice
            .positions
            .iter()
            .any(|run| run.kind == Kind::Copied && run.source.start == 0)
    );
    assert!(
        slice
            .positions
            .iter()
            .any(|run| run.kind == Kind::Copied && run.source.contains(&label))
    );
}

#[test]
fn literal_hidden_source_rejects_invalid_claims_and_unclaimed_changes() {
    let raw = "a界bc";
    let claims = [
        std::iter::once(1..2).collect::<Vec<_>>(),
        std::iter::once(0..9).collect::<Vec<_>>(),
        std::iter::once(2..4).collect::<Vec<_>>(),
        vec![1..4, 0..1],
        vec![0..2, 1..4],
        std::iter::once(1..1).collect::<Vec<_>>(),
    ];
    for hidden in claims {
        let line = LiteralLine::project_source_with_options_checked(
            raw,
            54,
            LiteralSource {
                raw,
                display: raw,
                hidden: &hidden,
            },
            super::super::line_layout::WrapOptions::CHARACTER,
            || Ok(()),
        )
        .unwrap();
        assert!(
            line.rows.iter().all(|row| row.positions.is_empty()),
            "{hidden:?}"
        );
    }
    let line = LiteralLine::project_source_with_options_checked(
        "aXbc",
        54,
        LiteralSource {
            raw,
            display: raw,
            hidden: std::slice::from_ref(&(1..4)),
        },
        super::super::line_layout::WrapOptions::CHARACTER,
        || Ok(()),
    )
    .unwrap();
    assert!(line.rows.iter().all(|row| row.positions.is_empty()));
    // Adjacent omitted spans and an omitted suffix retain explicit hidden
    // proof, but a fully omitted nonempty row gets no copied-empty anchor.
    let raw = "abcd";
    let line = LiteralLine::project_source_with_options_checked(
        "",
        54,
        LiteralSource {
            raw,
            display: raw,
            hidden: &[0..2, 2..4],
        },
        super::super::line_layout::WrapOptions::CHARACTER,
        || Ok(()),
    )
    .unwrap();
    assert!(
        line.rows[0]
            .positions
            .iter()
            .all(|run| run.kind == crate::render::provenance::Kind::Hidden)
    );
    assert_eq!(line.rows[0].positions.last().unwrap().source.end, raw.len());
}

#[test]
fn literal_hidden_consumption_cancels_after_validation() {
    let raw = "x".repeat(8192);
    let hidden: Vec<_> = (0..raw.len()).map(|at| at..at + 1).collect();
    let mut evidence = LiteralEvidence::new(
        LiteralSource {
            raw: &raw,
            display: &raw,
            hidden: &hidden,
        },
        &mut || Ok(()),
    )
    .unwrap();
    let mut positions = Vec::new();
    let mut checks = 0;
    let result = evidence.skip_hidden(0, &mut positions, &mut || {
        checks += 1;
        if checks == 2 {
            Err("cancelled".to_owned())
        } else {
            Ok(())
        }
    });
    std::assert_matches!(result, Err(ref error) if error == "cancelled");
    assert_eq!(evidence.hidden_at, 4096);
    assert_eq!(positions.len(), 4096);
}

#[test]
fn literal_checked_projection_cancels_inside_one_long_line() {
    let text = "界".repeat(50_000);
    let mut checks = 0;
    let result = LiteralLine::project_with_source_checked(&text, 54, &text, &text, || {
        checks += 1;
        if checks == 4 {
            Err("cancelled".to_owned())
        } else {
            Ok(())
        }
    });
    assert!(matches!(result, Err(error) if error == "cancelled"));
    assert_eq!(checks, 4);
}

#[test]
fn literal_rows_use_full_final_width_and_reserve_continuations() {
    for (text, expected) in [
        ("", vec![""]),
        ("abcd", vec!["abcd"]),
        ("abcde", vec!["abc", "de"]),
        ("abcdefg", vec!["abc", "defg"]),
        ("abcdefgh", vec!["abc", "def", "gh"]),
    ] {
        let line = LiteralLine::project(text, 4);
        let rows: Vec<_> = line
            .rows
            .iter()
            .map(|row| pere_text::strip_ansi(&row.text))
            .collect();
        assert_eq!(rows, expected);
        for (index, row) in line.rows.iter().enumerate() {
            assert_eq!(row.continued, index + 1 < line.rows.len());
        }
    }
}

#[test]
fn literal_rows_keep_tabs_clusters_and_sgr_across_boundaries() {
    let line = LiteralLine::project("\x1b[1ma\t表e\u{301}xy\x1b[0m", 5);
    let plain: String = line
        .rows
        .iter()
        .map(|row| pere_text::strip_ansi(&row.text))
        .collect();
    assert_eq!(plain, "a   表e\u{301}xy");
    assert_eq!(line.plain, plain);
    let mut canvas = super::super::canvas::Canvas::new(5, line.rows.len());
    for (index, row) in line.rows.iter().enumerate() {
        canvas.text(index, 0, &row.text, 5);
        assert_eq!(canvas.row(index)[0].attrs, pere_render::Face::BOLD);
    }
    assert!(
        line.rows
            .iter()
            .all(|row| crate::render::visible_width(&row.text) <= 5)
    );
    assert!(
        !line
            .rows
            .iter()
            .any(|row| pere_text::strip_ansi(&row.text).starts_with('\u{301}'))
    );
    assert_eq!(line.row_at_column(4), 1);
    for width in 0..=2 {
        let narrow = LiteralLine::project("表xyz", width);
        assert!(!narrow.rows.is_empty());
        assert!(!narrow.rows.last().unwrap().continued);
    }
    let emoji = LiteralLine::project("abc👩\u{200d}💻def", 5);
    assert!(
        emoji
            .rows
            .iter()
            .any(|row| row.text.contains("👩\u{200d}💻"))
    );
}
