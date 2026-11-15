#[test]
fn decimal_escape_parameters_cover_u32_boundaries() {
    let mut output = Vec::with_capacity(64);
    for (value, expected) in [
        (0, "0"),
        (9, "9"),
        (10, "10"),
        (255, "255"),
        (u32::MAX, "4294967295"),
    ] {
        output.clear();
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            push_decimal(&mut output, value);
        });
        assert_eq!(output, expected.as_bytes());
        assert_eq!(allocations, 0);
    }
}

#[test]
fn encoded_styles_round_trip_colours_and_attributes() {
    let text = "\x1b[38;2;10;20;30;48;5;200;1;2;3;4;7;9;53mA\x1b[0mB\x1b[38;5;21;48;2;40;50;60mC";
    let mut source = Canvas::new(3, 1);
    source.text(0, 0, text, 3);
    let mut output = Vec::new();
    source.encode(source.row(0), &mut None, &mut output);
    let mut decoded = Canvas::new(3, 1);
    decoded.text(0, 0, std::str::from_utf8(&output).unwrap(), 3);
    assert_eq!(decoded.row_text(0), "ABC");
    let row = decoded.row(0);
    assert_eq!(decoded.palette.rgb_of(row[0].fg), Some([10, 20, 30]));
    assert_eq!(decoded.palette.indexed_of(row[0].bg), Some(200));
    assert_eq!(
        row[0].attrs,
        Face::BOLD
            | Face::DIM
            | Face::ITALIC
            | Face::UNDERLINE
            | Face::REVERSE
            | Face::STRIKE
            | Face::OVERLINE
    );
    assert_eq!(
        (row[1].fg, row[1].bg, row[1].attrs),
        (DEFAULT_COLOR, DEFAULT_COLOR, 0)
    );
    assert_eq!(decoded.palette.indexed_of(row[2].fg), Some(21));
    assert_eq!(decoded.palette.rgb_of(row[2].bg), Some([40, 50, 60]));
    assert_eq!(row[2].attrs, 0);
}

#[test]
fn temporary_background_encoding_preserves_palette_cells_and_reverse_video() {
    for reversed in [false, true] {
        let mut original = Canvas::new(1, 1);
        original.text(0, 0, "\x1b[38;5;196m\x1b[48;5;21mX", 1);
        let mut cell = original.row(0)[0];
        if reversed {
            cell.attrs |= Face::REVERSE;
        }
        assert_eq!(original.palette.indexed_of(cell.fg), Some(196));
        assert_eq!(original.palette.indexed_of(cell.bg), Some(21));
        let generation = original.generation();
        let before = original.row(0).to_vec();
        let mut output = Vec::new();
        original.encode_background(&cell, Some([150, 100, 100]), &mut output);
        let mut decoded = Canvas::new(1, 1);
        decoded.text(0, 0, std::str::from_utf8(&output).unwrap(), 1);
        assert_eq!(decoded.row_text(0), "X");
        let actual = decoded.row(0)[0];
        let channel = if reversed { actual.fg } else { actual.bg };
        assert_eq!(decoded.palette.rgb_of(channel), Some([150, 100, 100]));
        assert_eq!(actual.attrs, cell.attrs);
        assert_eq!(original.row(0), before);
        assert_eq!(original.generation(), generation);
        output.clear();
        original.encode_background(&cell, None, &mut output);
        let mut restored = Canvas::new(1, 1);
        restored.text(0, 0, std::str::from_utf8(&output).unwrap(), 1);
        assert_eq!(restored.row_text(0), "X");
        assert_eq!(
            restored.palette.indexed_of(restored.row(0)[0].fg),
            Some(196)
        );
        assert_eq!(restored.palette.indexed_of(restored.row(0)[0].bg), Some(21));
    }
}

#[test]
fn scoped_attribute_suppression_covers_writes_patches_and_copy_without_allocating() {
    use super::{Canvas, Patch, Style};
    use pere_render::Face;
    let mut canvas = Canvas::new(20, 4);
    let mut source = Canvas::new(20, 4);
    source.text(0, 0, "\x1b[4;1munderlined", 20);
    let draw = |canvas: &mut Canvas| {
        canvas.without_attributes(Face::UNDERLINE, |canvas| {
            canvas.text_mapped(0, 0, "\x1b[4;1mλ界", 20);
            canvas.set_style(
                1,
                0,
                8,
                Style {
                    attrs: Face::UNDERLINE | Face::BOLD,
                    ..Style::PLAIN
                },
            );
            canvas.patch(
                2,
                0,
                8,
                Patch {
                    attrs: Face::UNDERLINE | Face::ITALIC,
                    ..Patch::default()
                },
            );
            for row in 0..3 {
                assert!(
                    canvas
                        .row(row)
                        .iter()
                        .all(|cell| cell.attrs & Face::UNDERLINE == 0)
                );
            }
            canvas.copy_from(&source);
            assert!(
                canvas
                    .row(0)
                    .iter()
                    .all(|cell| cell.attrs & Face::UNDERLINE == 0)
            );
            assert_ne!(canvas.row(0)[0].attrs & Face::BOLD, 0);
            Err::<(), ()>(())
        })
    };
    assert!(draw(&mut canvas).is_err());
    let (_, count) = crate::alloc_count::count_allocations(|| {
        for _ in 0..20 {
            assert!(draw(&mut canvas).is_err());
        }
    });
    assert_eq!(count, 0);
    canvas.text(3, 0, "\x1b[4mnormal", 20);
    assert_ne!(canvas.row(3)[0].attrs & Face::UNDERLINE, 0);
}

use super::*;

fn canvas(width: usize) -> Canvas {
    Canvas::new(width, 2)
}

#[test]
fn styled_text_becomes_cells_and_other_escapes_are_dropped() {
    let mut canvas = canvas(20);
    let end = canvas.text(
        0,
        0,
        "a\x1b]2;PWNED\x07b\x1b(0c\x1b[2Kd\x1b[6n\x1b[31me\x1b[0m\u{9b}f\u{202e}g\r",
        20,
    );
    // ESC ( is dropped with its next byte, as the old row backstop did.
    assert_eq!(canvas.row_text(0).trim_end(), "ab0cdefg");
    assert_eq!(end, 8);
    let red = canvas.row(0)[5];
    assert_eq!(canvas.palette.values[usize::from(red.fg)], 1);
    assert_eq!(canvas.row(0)[6].fg, DEFAULT_COLOR);
}

#[test]
fn hostile_text_keeps_only_its_glyphs_and_colours() {
    let mut canvas = canvas(40);
    canvas.text(
        0,
        0,
        "a\x1b]2;PWNED\x07b\x1b]52;c;eA==\x1b\\c\x1b[6nd\x1b[?1049le\x07f\rg\th\u{009b}2Ji\u{202E}j\x1b(0k\x1bPtmux;x\x1b\\l\x1b",
        40,
    );
    assert_eq!(canvas.row_text(0).trim_end(), "abcdefg h2Jij0kl");
    canvas.text(
        1,
        0,
        "a\x1b[1;1Hb\x1b[3Cc\x1b[5;9fd\x1b[2Ae\x1b[10Gf\x1b[2dg",
        40,
    );
    assert_eq!(canvas.row_text(1).trim_end(), "abcdefg");
}

#[test]
fn tabs_expand_to_stops_and_clip_at_the_limit() {
    let mut canvas = canvas(30);
    canvas.text(
        0,
        0,
        "\x1b[32mround\torder\tbackend\tvery-long-value\r\x1b[0m",
        24,
    );
    let text = canvas.row_text(0);
    assert!(text.starts_with("round   order   backend "));
    assert!(canvas.row(0)[23].fg != DEFAULT_COLOR);
    assert_eq!(canvas.row(0)[24], BLANK);
}

#[test]
fn wide_glyphs_take_two_cells_and_never_split_at_the_limit() {
    let mut canvas = canvas(10);
    let end = canvas.text(0, 0, "a漢字b", 4);
    assert_eq!(end, 3);
    let row = canvas.row(0);
    assert!(row[1].is_wide_lead() && row[2].is_wide_continuation());
    assert_eq!(canvas.row_text(0), "a漢       ");
    // Overwriting half of a wide glyph blanks the other half.
    canvas.text(0, 2, "x", 1);
    assert_eq!(canvas.row_text(0), "a x       ");
}

#[test]
fn link_index_and_paint_share_geometry_across_style_changes() {
    use crate::render::{Drawn, RenderOutput};
    let link = crate::tui::faces::LINK.ansi;
    let continuation = crate::tui::faces::link_continuation();
    let cases = [
        format!("{link}👨‍\x1b[1m👩‍👧‍👦\x1b[22m\x1b[0m {link}B\x1b[0m"),
        format!("{link}❤\x1b[0m{continuation}\x1b[1m️\x1b[22m\x1b[0m {link}B\x1b[0m"),
        format!("{link}👍\x1b[1m🏽\x1b[22m\x1b[0m {link}B\x1b[0m"),
    ];
    for row in cases {
        let mut output = RenderOutput::default();
        output.text = row.clone();
        output.source_lines = vec![Some(1)];
        output.source_first_lines = vec![Some(1)];
        output.drawn = vec![Drawn::link(0, 1), Drawn::link(1, 2)];
        output.index_rows();
        assert_eq!(
            output
                .links()
                .iter()
                .map(|hit| (hit.start, hit.end))
                .collect::<Vec<_>>(),
            [(0, 2), (3, 4)]
        );
        let mut canvas = canvas(8);
        assert_eq!(canvas.text(0, 0, &row, 8), 4);
        assert!(canvas.row(0)[0].is_wide_lead() && canvas.row(0)[1].is_wide_continuation());
        assert_eq!(canvas.glyph(&canvas.row(0)[3], &mut [0; 4]), Some("B"));
    }
    let row = format!("A⌚\u{fe0e}{link}x\x1b[0mZ");
    let mut output = RenderOutput::default();
    output.text = row.clone();
    output.source_lines = vec![Some(1)];
    output.source_first_lines = vec![Some(1)];
    output.drawn = vec![Drawn::link(0, 1)];
    output.index_rows();
    assert_eq!(
        output
            .links()
            .iter()
            .map(|hit| (hit.start, hit.end))
            .collect::<Vec<_>>(),
        [(3, 4)]
    );
    let mut canvas = canvas(8);
    assert_eq!(canvas.text(0, 0, &row, 8), 5);
    assert_eq!(canvas.glyph(&canvas.row(0)[3], &mut [0; 4]), Some("x"));
}

#[test]
fn zero_width_characters_join_their_base_cell() {
    let mut canvas = canvas(10);
    canvas.text_mapped(0, 0, "e\u{301}x❤\u{fe0f}", 10);
    assert!(canvas.has_cluster(0));
    assert_eq!(canvas.row_text(0).trim_end(), "e\u{301}x❤\u{fe0f}");
    assert_eq!(canvas.char_columns(2, 3), Some((1, 2)));
}

#[test]
fn emoji_presentation_selector_makes_a_narrow_base_wide() {
    let mut canvas = canvas(10);
    let end = canvas.text_mapped(0, 0, "❤\u{fe0f}x", 10);
    assert_eq!(end, 3);
    let row = canvas.row(0);
    assert!(row[0].is_wide_lead() && row[1].is_wide_continuation());
    assert_eq!(row[2].glyph, u32::from(b'x'));
    assert_eq!(canvas.char_columns(0, 2), Some((0, 2)));
    // No room for the second column: the glyph is dropped, not overflowed.
    canvas.text(1, 0, "ab❤\u{fe0f}", 3);
    assert_eq!(canvas.row_text(1), "ab        ");
    // A selector that asks for text presentation keeps one column.
    assert_eq!(canvas.text(1, 0, "a\u{fe0f}b", 10), 2);

    let text = "A⌚\u{fe0e}xZ";
    assert_eq!(canvas.text_mapped(0, 0, text, 10), 5);
    assert!(canvas.row(0)[1].is_wide_lead());
    assert!(canvas.row(0)[2].is_wide_continuation());
    assert_eq!(canvas.row(0)[3].glyph, u32::from(b'x'));
    assert_eq!(canvas.char_columns(3, 4), Some((3, 4)));
    assert_eq!(canvas.text(1, 0, "A⌚\u{fe0e}xZ", 2), 1);
    assert_eq!(canvas.text(1, 0, "A⌚\u{fe0e}xZ", 3), 3);
}

#[test]
fn joined_emoji_sequences_take_the_two_columns_a_terminal_draws() {
    let mut canvas = canvas(12);
    let family = "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}";
    let end = canvas.text_mapped(0, 0, &format!("{family}x"), 12);
    assert_eq!(end, 3);
    let row = canvas.row(0);
    assert!(row[0].is_wide_lead() && row[1].is_wide_continuation());
    assert_eq!(row[2].glyph, u32::from(b'x'));
    // A skin tone modifier joins its base the same way.
    assert_eq!(canvas.text_mapped(1, 0, "\u{1f44d}\u{1f3fd}x", 12), 3);
    // One width function: the renderer counts the same columns.
    assert_eq!(crate::render::visible_width(family), 2);
}

#[test]
fn framed_block_rows_take_the_columns_the_renderer_measured() {
    // Every framed block kind, with both presentation selectors, a joined family,
    // CJK and a skin tone: the canvas draws each rendered row in exactly
    // the columns `visible_width` counted, so the right border lands in
    // the frame's last column.
    let hearts = "\u{2764}\u{fe0f}⌚\u{fe0e}".repeat(10);
    let line = format!(
        "let x = \"{hearts}\"; \u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467} 漢字かな混じり文 \u{1f44d}\u{1f3fd} ok"
    );
    let mut source = String::from("* H\n:PROPERTIES:\n:X: ");
    source.push_str(&line);
    source.push_str("\n:END:\n");
    for kind in ["src rust", "example", "quote", "verse", "center"] {
        let end = kind.split(' ').next().unwrap_or(kind);
        source.push_str(&format!("#+begin_{kind}\n{line}\n#+end_{end}\n"));
    }
    source.push_str(&format!("| a | {hearts} |\n| {line} | b |\n"));
    for width in [100, 54] {
        let text =
            crate::render::render_view(&source, width, true, &crate::folds::Folds::new(), true)
                .text;
        let mut canvas = Canvas::new(width, 1);
        let mut framed = 0;
        for row in text.lines() {
            let measured = crate::render::visible_width(row);
            canvas.begin_frame(width, 1);
            let end = canvas.text(0, 0, row, width);
            assert_eq!(end, measured, "{width}: {row:?}");
            let drawn = canvas.row_text(0);
            if drawn.trim_end().ends_with(['│', '╮', '╯']) {
                framed += 1;
                let last = &canvas.row(0)[measured - 1];
                assert!(
                    [u32::from('│'), u32::from('╮'), u32::from('╯')].contains(&last.glyph),
                    "{width}: {drawn:?}"
                );
            }
        }
        assert!(framed > 10, "{width}: {text}");
    }
}

#[test]
fn an_unchanged_cluster_keeps_its_cell_across_frames() {
    let mut canvas = canvas(10);
    canvas.text(0, 0, "e\u{301} ❤\u{fe0f}", 10);
    let first = canvas.row(0).to_vec();
    canvas.begin_frame(10, 2);
    canvas.text(0, 0, "e\u{301} ❤\u{fe0f}", 10);
    assert_eq!(canvas.row(0), &first[..]);
    canvas.text(1, 0, "e\u{302}", 10);
    assert_ne!(canvas.row(1)[0], first[0]);
}

#[test]
fn patches_follow_character_columns() {
    let mut canvas = canvas(20);
    canvas.text_mapped(0, 2, "\x1b[1mBanana\x1b[0m bread", 18);
    canvas.patch_chars(0, &[(0, 6)], Patch::background([139, 0, 0]));
    let row = canvas.row_ansi(0);
    let mut decoded = Canvas::new(20, 1);
    decoded.text(0, 0, &row, 20);
    assert!(decoded.row_text(0).contains("Banana"));
    for cell in &decoded.row(0)[2..8] {
        assert_eq!(cell.attrs, Face::BOLD);
        assert_eq!(decoded.palette.rgb_of(cell.bg), Some([139, 0, 0]));
    }
    canvas.fill_background(0, 0, 20, [24, 24, 24]);
    let row = canvas.row(0);
    assert_eq!(canvas.palette.rgb_of(row[0].bg), Some([24, 24, 24]));
    assert_eq!(canvas.palette.rgb_of(row[2].bg), Some([139, 0, 0]));
    assert_eq!(canvas.palette.rgb_of(row[19].bg), Some([24, 24, 24]));
}

#[test]
fn pulse_colour_steps_do_not_allocate() {
    use std::time::{Duration, Instant};
    let mut canvas = canvas(20);
    let mut pulse = super::super::pulse::LinkPulse::new(0, String::new());
    pulse.started = Instant::now();
    let text = "\x1b[38;2;81;175;239mlanding";
    canvas.text_mapped(0, 0, text, 20);
    let span = canvas.pulse_columns("");
    let draw = |canvas: &mut Canvas, micros| {
        canvas.text_mapped(0, 0, text, 20);
        super::super::pulse::paint(
            canvas,
            0,
            &pulse,
            pulse.started + Duration::from_micros(micros),
            None,
            span,
        );
    };
    for millis in (0..800).step_by(4) {
        draw(&mut canvas, millis * 1_000);
    }
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for millis in (0..800).step_by(4) {
            draw(&mut canvas, millis * 1_000 + 2_000);
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn pulse_lightens_blue_links_only() {
    let mut canvas = canvas(20);
    canvas.text_mapped(0, 0, "go \x1b[38;2;81;175;239mLink\x1b[0m here", 20);
    let (from, to) = canvas.pulse_columns("Link here").unwrap();
    assert_eq!((from, to), (3, 12));
    canvas.pulse(0, from, to, [44, 93, 164], 1.0);
    let row = canvas.row(0);
    assert_eq!(canvas.palette.rgb_of(row[3].fg), Some([235, 242, 255]));
    assert_eq!(row[8].fg, DEFAULT_COLOR);
    assert_eq!(canvas.palette.rgb_of(row[8].bg), Some([44, 93, 164]));
    assert_eq!(canvas.pulse_columns(""), Some((0, 12)));
    // A known start covers that occurrence rather than the first.
    let mut repeated = Canvas::new(20, 2);
    repeated.text_mapped(0, 0, "let x = x + 1;", 20);
    assert_eq!(repeated.pulse_columns("x"), Some((4, 5)));
    assert_eq!(repeated.pulse_columns_at("x", Some(8)), Some((8, 9)));
    // A start that does not hold the needle falls back to the first.
    assert_eq!(repeated.pulse_columns_at("x", Some(2)), Some((4, 5)));
}

#[test]
fn copies_remap_colours_and_clusters() {
    let mut source = canvas(8);
    source.text(0, 0, "\x1b[38;2;1;2;3mé\u{301}", 8);
    let mut target = canvas(8);
    target.text(1, 0, "\x1b[38;2;9;9;9mz", 8);
    target.begin_frame(8, 2);
    target.copy_from(&source);
    assert_eq!(target.row_text(0).trim_end(), "é\u{301}");
    assert_eq!(target.palette.rgb_of(target.row(0)[0].fg), Some([1, 2, 3]));
}

fn rect(x: usize, y: usize, width: usize, height: usize) -> Rect {
    Rect {
        x,
        y,
        width,
        height,
    }
}

#[test]
fn covered_chrome_never_records_overpainted_pixels() {
    use super::super::{cell_map::PaintRole, window};
    let mut canvas = Canvas::new(20, 3);
    let layout = window::FrameLayout::in_rect(
        window::FrameId(0),
        window::WindowId::FIRST,
        rect(0, 0, 20, 3),
        window::PanelRequest::default(),
        0,
    );
    for role in [
        PaintRole::Header,
        PaintRole::Modeline,
        PaintRole::Tree,
        PaintRole::Divider,
    ] {
        for layer in 0..5 {
            let mut covered = layout;
            let chrome = rect(0, 1, 20, 1);
            match layer {
                0 => covered.panel.prompt = chrome,
                1 => covered.panel.candidates = chrome,
                2 => covered.prefix_menu = Some(chrome),
                3 => covered.link_preview = Some(chrome),
                _ => covered.echo = chrome,
            }
            canvas.begin_frame(20, 3);
            canvas.permit_kept_body(false);
            assert!(canvas.plan_chrome(covered, role, chrome, Some(1)));
            assert!(
                canvas.positions.pending_paint_at(0).is_none(),
                "covered chrome must leave no reusable record"
            );
            // Removing the cover must compose, even with identical chrome
            // identity: the previous frame's cells belonged to the panel.
            canvas.begin_frame(20, 3);
            canvas.permit_kept_body(true);
            assert!(canvas.plan_chrome(layout, role, chrome, Some(1)));
            assert!(canvas.positions.pending_paint_at(0).is_some());
        }
    }
}

#[test]
fn retained_gaps_follow_surface_dimensions_with_unchanged_protected_rectangles() {
    use super::super::{cell_map::PaintRole, window};

    fn layout(width: usize, height: usize) -> window::FrameLayout {
        window::FrameLayout::in_rect(
            window::FrameId(0),
            window::WindowId::FIRST,
            rect(0, 0, width, height),
            window::PanelRequest::default(),
            0,
        )
    }
    fn present(canvas: &mut Canvas, width: usize, height: usize, protected: Option<Rect>) {
        canvas.begin_frame(width, height);
        canvas.permit_kept_body(true);
        if let Some(protected) = protected {
            canvas.plan_chrome(layout(width, height), PaintRole::Echo, protected, Some(1));
        }
        for row in 0..height {
            canvas.text(row, 0, &"X".repeat(width), width);
        }
        canvas.positions.completed();
        canvas.verified_surface();
    }

    let body = rect(2, 1, 8, 2);
    for protected in [Some(body), None] {
        let mut canvas = Canvas::new(100, 8);
        // Populate the cache before an empty protected shape as well.
        present(&mut canvas, 100, 8, Some(body));
        canvas.begin_retained_frame(100, 8, layout(100, 8), true);
        let capacity = (canvas.gap_shape.capacity(), canvas.gaps.capacity());
        for (width, height) in [(100, 8), (54, 6), (100, 8), (100, 6), (54, 8)] {
            present(&mut canvas, width, height, protected);
            canvas.begin_retained_frame(width, height, layout(width, height), true);
            assert_eq!(
                (canvas.gap_shape.capacity(), canvas.gaps.capacity()),
                capacity
            );
            for row in 0..height {
                let expected: String = (0..width)
                    .map(|column| {
                        if protected.is_some_and(|rect| {
                            (rect.y..rect.y + rect.height).contains(&row)
                                && (rect.x..rect.x + rect.width).contains(&column)
                        }) {
                            'X'
                        } else {
                            ' '
                        }
                    })
                    .collect();
                assert_eq!(
                    canvas.row_text(row),
                    expected,
                    "{width}x{height}, row {row}"
                );
            }
        }
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..8 {
                canvas.verified_surface();
                canvas.begin_retained_frame(54, 8, layout(54, 8), true);
            }
        });
        assert_eq!(allocations, 0);
    }
}

#[test]
fn retained_body_clears_only_distinct_named_rows_without_allocating() {
    let mut canvas = Canvas::new(12, 100);
    let body = rect(1, 2, 8, 96);
    for y in 0..100 {
        canvas.text(y, 0, "xxxxxxxxxxxx", 12);
    }
    canvas.damage.clear();
    canvas.protected_body = Some(body);
    canvas.body.kept = Some(KeptBody {
        body,
        painted: [None; 3],
        overlap: None,
    });
    let (_, allocations) = crate::alloc_count::count_allocations(|| canvas.clear_planned_body());
    assert_eq!(allocations, 0);
    assert!(canvas.damage().is_empty());
    assert_eq!(canvas.row_text(50), "xxxxxxxxxxxx");

    canvas.protected_body = Some(body);
    canvas.body.kept = Some(KeptBody {
        body,
        painted: [Some(80), Some(4), Some(4)],
        overlap: None,
    });
    let (_, allocations) = crate::alloc_count::count_allocations(|| canvas.clear_planned_body());
    assert_eq!(allocations, 0);
    assert_eq!(
        canvas.damage(),
        &[
            pere_render::Rect::new(1, 4, 8, 1),
            pere_render::Rect::new(1, 80, 8, 1)
        ]
    );
    assert_eq!(canvas.row_text(4), "x        xxx");
    assert_eq!(canvas.row_text(80), "x        xxx");
    assert_eq!(canvas.row_text(50), "xxxxxxxxxxxx");
    let down = super::super::cell_map::BodyOverlap {
        accepted: body.y + 1,
        current: body.y,
        len: body.height - 1,
    };
    let up = super::super::cell_map::BodyOverlap {
        accepted: body.y,
        current: body.y + 1,
        len: body.height - 1,
    };
    canvas.damage.reserve(body.height * 2);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        canvas.shift_body(body, down);
        canvas.protected_body = Some(body);
        canvas.body.kept = Some(KeptBody {
            body,
            painted: [Some(body.y + 2), None, None],
            overlap: Some(down),
        });
        canvas.clear_planned_body();
        canvas.shift_body(body, up);
    });
    assert_eq!(allocations, 0, "warm shifted canvas rows");
}

#[test]
fn shifted_body_preserves_neighbor_cluster_columns() {
    let mut canvas = Canvas::new(80, 4);
    let body = rect(30, 1, 40, 2);
    canvas.text(1, 0, &"a".repeat(80), 80);
    canvas.text(2, 0, &"b".repeat(80), 80);
    canvas.cluster_columns[2] = (1 << 4) | (1 << 35);
    canvas.cluster_columns[5] = 1 << 1;
    canvas.cluster_rows[1] = true;
    canvas.cluster_rows[2] = true;
    canvas.shift_body(
        body,
        super::super::cell_map::BodyOverlap {
            accepted: 2,
            current: 1,
            len: 1,
        },
    );
    assert_eq!(canvas.cluster_columns[2], 1 << 4);
    assert_eq!(canvas.cluster_columns[3], 1 << 1);
    assert!(canvas.has_cluster(1));
    assert_eq!(
        canvas.row_text(1),
        format!("{}{}{}", "a".repeat(30), "b".repeat(40), "a".repeat(10))
    );
}

#[test]
fn region_text_and_reads_use_local_coordinates_and_clip_every_edge() {
    let mut canvas = Canvas::new(10, 5);
    for y in 0..5 {
        canvas.text(y, 0, "..........", 10);
    }
    {
        let mut region = canvas.region(rect(2, 1, 4, 2));
        assert_eq!((region.width(), region.height()), (4, 2));
        assert_eq!(region.text(0, 0, "abcdef", usize::MAX), 4);
        assert_eq!(region.text(1, 1, "xyz!", 4), 4);
        assert_eq!(region.text(2, 0, "outside", 10), 0);
        assert_eq!(region.text(usize::MAX, 0, "outside", 10), 0);
        assert_eq!(region.text(0, 4, "outside", 10), 4);
        assert_eq!(region.text(0, usize::MAX, "outside", 10), usize::MAX);
        assert_eq!(region.text(0, 0, "outside", 0), 0);
        assert_eq!(region.row(0).len(), 4);
        assert_eq!(region.row(2), &[]);
        assert_eq!(region.row(usize::MAX), &[]);
        let mut scratch = [0; 4];
        assert_eq!(region.glyph(&region.row(0)[0], &mut scratch), Some("a"));
    }
    assert_eq!(
        canvas.text_rows(),
        [
            "..........",
            "..abcd....",
            "...xyz....",
            "..........",
            ".........."
        ]
    );
    let region = canvas.region(rect(8, 4, usize::MAX, usize::MAX));
    assert_eq!((region.width(), region.height()), (2, 1));
    let mut region = canvas.region(rect(usize::MAX, usize::MAX, 5, 5));
    assert_eq!((region.width(), region.height()), (0, 0));
    region.text(0, 0, "x", 1);
    region.clear_row(0);
    assert!(region.row(0).is_empty());
}

#[test]
fn region_wide_glyphs_and_cleanup_stay_inside_the_rectangle() {
    let mut canvas = Canvas::new(12, 2);
    canvas.text(0, 0, "漢....漢....", 12);
    let outside = [canvas.row(0)[0], canvas.row(0)[7]];
    {
        let mut region = canvas.region(rect(1, 0, 6, 2));
        assert_eq!(region.text(0, 0, "abcdef", 6), 6);
        assert_eq!(region.text(1, 0, "abcde漢", 6), 5);
        assert_eq!(region.text(1, 0, "abcd❤\u{fe0f}", 5), 5);
        assert_eq!(region.row(1)[4].glyph, u32::from(b' '));
        region.clear_row(1);
        assert_eq!(region.text(1, 0, "a漢", 6), 3);
        region.text(1, 2, "x", 1);
        assert_ne!(region.row(1)[1].flags & StyledCell::ERASED, 0);
        region.text(1, 0, "a漢", 6);
        region.text(1, 1, "x", 1);
        assert!(!region.row(1)[2].is_wide_continuation());
    }
    assert_eq!(outside, [canvas.row(0)[0], canvas.row(0)[7]]);
    assert_eq!(canvas.row_text(1), " ax         ");
}

/// A glyph fill leaves the cells, wide-glyph cleanup and cursor that
/// one-cell text writes and a patch leave, and allocates nothing.
#[test]
fn glyph_fill_matches_cell_writes_and_patches() {
    let patch = Patch {
        fg: Some([200, 10, 10]),
        bg: None,
        attrs: Face::BOLD,
    };
    let seed = |canvas: &mut Canvas| {
        canvas.text(0, 0, "\x1b[33m漢a漢b漢c漢d漢", 14);
        canvas.text(1, 0, "ab漢cd漢ef漢gh", 14);
        canvas.set_cursor(Some((5, 0)));
    };
    for (region_x, region_width) in [(0, 14), (1, 9), (3, 6), (2, 1)] {
        for x in 0..region_width + 1 {
            for n in [0, 1, 2, 3, 7, usize::MAX] {
                let bounds = rect(region_x, 0, region_width, 2);
                let mut expected = Canvas::new(14, 2);
                seed(&mut expected);
                {
                    let mut region = expected.region(bounds);
                    for column in x..x.saturating_add(n).min(region_width) {
                        region.text(0, column, "─", 1);
                        region.patch(0, column, column + 1, patch);
                    }
                }
                let mut filled = Canvas::new(14, 2);
                seed(&mut filled);
                let ((), allocations) = crate::alloc_count::count_allocations(|| {
                    let mut region = filled.region(bounds);
                    let style = region.patched_style(patch);
                    region.fill_glyph(0, x, n, '─', style);
                });
                assert_eq!(allocations, 0);
                let case = format!("region {region_x}+{region_width}, x {x}, n {n}");
                assert_eq!(filled.row(0), expected.row(0), "{case}");
                assert_eq!(filled.row(1), expected.row(1), "{case}");
                assert_eq!(filled.cursor(), expected.cursor(), "{case}");
            }
        }
    }
}

#[test]
fn region_mapped_text_effects_and_elision_use_local_columns() {
    let mut canvas = Canvas::new(14, 4);
    let bg = [38, 38, 38];
    let highlight = [64, 61, 57];
    {
        let mut region = canvas.region(rect(3, 1, 8, 2));
        assert_eq!(region.text_mapped(0, 1, "é漢 link-too-long", 7), 8);
        assert_eq!(region.plain(), "é漢 lin");
        assert_eq!(region.char_columns(1, 2), Some((2, 4)));
        assert_eq!(region.byte_columns(2, 5), Some((2, 4)));
        assert_eq!(region.pulse_columns("lin"), Some((5, 8)));
        region.patch_chars(0, &[(1, 2)], Patch::background(highlight));
        region.fill_background(0, 0, usize::MAX, bg);
        region.pulse(1, 0, usize::MAX, highlight, 1.0);
        region.set_style(
            1,
            6,
            usize::MAX,
            Style {
                attrs: Face::BOLD,
                ..Style::PLAIN
            },
        );
        region.patch(2, 0, usize::MAX, Patch::background(highlight));
        region.patch(0, usize::MAX, usize::MAX, Patch::background(highlight));
        assert_eq!(region.text_mapped_elided(1, 1, "ab漢cd", 4), 4);
        assert_eq!(region.plain(), "ab");
        assert_eq!(region.char_columns(0, 2), Some((1, 3)));
    }
    for y in 0..4 {
        for x in 0..14 {
            if !(1..3).contains(&y) || !(3..11).contains(&x) {
                assert_eq!(canvas.row(y)[x], BLANK);
            }
        }
    }
    assert_eq!(canvas.palette.rgb_of(canvas.row(1)[5].bg), Some(highlight));
    assert_eq!(canvas.palette.rgb_of(canvas.row(1)[3].bg), Some(bg));
    assert_eq!(canvas.row_text(2).trim_end(), "    ab…");
    assert_eq!(canvas.row(2)[9].attrs, Face::BOLD);
    canvas.region(rect(3, 1, 8, 2)).clear_row(0);
    assert!(canvas.row(1).iter().all(|cell| *cell == BLANK));
}

#[test]
fn presenter_batches_inside_damage_without_crossing_kept_columns() {
    use super::super::presenter::ScreenPresenter;
    let mut presenter = ScreenPresenter::default();
    let mut canvas = Canvas::new(80, 1);
    canvas.text(0, 0, &"a".repeat(80), 80);
    presenter.present(&mut Vec::new(), &mut canvas).unwrap();
    canvas.begin_frame(80, 1);
    let changed = "ba".repeat(40);
    canvas.text(0, 0, &changed, 80);
    let mut output = Vec::new();
    presenter.present(&mut output, &mut canvas).unwrap();
    assert!(
        presenter.last_written().bytes < 160,
        "one damaged row must not pay a cursor/style sequence for each changed cell"
    );
    assert!(pere_text::strip_ansi(std::str::from_utf8(&output).unwrap()).contains(&changed[..79]));

    let mut presenter = ScreenPresenter::default();
    let mut canvas = Canvas::new(16, 1);
    canvas.text(0, 0, "aaaKEEP-CELLSaaa", 16);
    presenter.present(&mut Vec::new(), &mut canvas).unwrap();
    canvas.begin_frame(16, 1);
    canvas.text(0, 0, "bbbKEEP-CELLSbbb", 16);
    canvas.damage.clear();
    canvas.damage_span(0, 0, 3);
    canvas.damage_span(0, 13, 16);
    output.clear();
    presenter.present(&mut output, &mut canvas).unwrap();
    let text = pere_text::strip_ansi(std::str::from_utf8(&output).unwrap());
    assert!(text.contains("bbb"));
    assert!(
        !text.contains("KEEP-CELLS"),
        "retained columns never enter row batching"
    );
}

#[test]
fn partial_clear_retires_only_its_own_clusters() {
    let mut canvas = Canvas::new(170, 2);
    canvas.text(0, 1, "e\u{301}", 2);
    canvas.text(0, 130, "e\u{301}", 2);
    canvas.clear_row_in(0, 0..85);
    assert!(
        canvas.has_cluster(0),
        "the kept neighbour still has a cluster"
    );
    canvas.clear_row_in(0, 85..170);
    assert!(
        !canvas.has_cluster(0),
        "no stale whole-row write flag remains"
    );
    canvas.text(1, 63, "e\u{301}", 2);
    canvas.clear_row_in(1, 63..65);
    assert!(!canvas.has_cluster(1), "a clear can cross bitset words");
}

#[test]
fn region_tabs_styles_and_cluster_row_clearing() {
    let mut canvas = Canvas::new(20, 2);
    canvas.text(0, 0, "e\u{301}", 2);
    {
        let mut region = canvas.region(rect(3, 0, 12, 2));
        assert_eq!(region.text_mapped(0, 1, "a\tb", 11), 6);
        assert_eq!(region.char_columns(1, 2), Some((2, 5)));
        region.clear_row(0);
        // The text starts at frame column 6, which is not a tab stop.
        assert_eq!(region.text_mapped(0, 3, "a\tb", 12), 8);
        assert_eq!(region.char_columns(0, 1), Some((3, 4)));
        assert_eq!(region.char_columns(1, 2), Some((4, 7)));
        assert_eq!(region.char_columns(2, 3), Some((7, 8)));
        assert!(
            region.row(0)[4..7]
                .iter()
                .all(|cell| cell.glyph == u32::from(b' '))
        );
        region.clear_row(0);
        assert_eq!(region.text_mapped(0, 3, "a\tb", 3), 6);
        assert_eq!(region.plain(), "a\t");
        assert_eq!(region.char_columns(1, 2), Some((4, 6)));
        assert_eq!(region.char_columns(2, 3), None);
        assert!(
            region.row(0)[4..6]
                .iter()
                .all(|cell| cell.glyph == u32::from(b' '))
        );
        region.clear_row(0);
        assert_eq!(
            region.text_styled(
                1,
                0,
                "x",
                12,
                Style {
                    attrs: Face::ITALIC,
                    ..Style::PLAIN
                }
            ),
            1
        );
        region.text_face(
            1,
            1,
            "y",
            12,
            &FaceSpec {
                fg: Some([1, 2, 3]),
                bg: None,
                attrs: Face::BOLD,
                ansi: "",
            },
        );
        assert_eq!(region.row(1)[0].attrs, Face::ITALIC);
        assert_eq!(region.row(1)[1].attrs, Face::BOLD);
    }
    assert!(canvas.has_cluster(0));
    assert_eq!(canvas.row_text(0).trim_end(), "e\u{301}");
    assert_eq!(canvas.palette.rgb_of(canvas.row(1)[4].fg), Some([1, 2, 3]));
}

#[test]
fn warm_text_and_patches_do_not_allocate() {
    let mut canvas = canvas(40);
    let line = "\x1b[38;2;81;175;239mLink\x1b[0m e\u{301} 漢字\tend";
    let rect = rect(2, 1, 37, 1);
    let mut region = canvas.region(rect);
    region.text_mapped(0, 0, line, 37);
    region.patch(0, 0, 4, Patch::background([64, 61, 57]));
    region.fill_background(0, 0, 37, [38, 38, 38]);
    region.pulse(0, 0, 4, [64, 61, 57], 1.0);
    let ((), count) = crate::alloc_count::count_allocations(|| {
        for _ in 0..10 {
            canvas.begin_frame(40, 2);
            let mut region = canvas.region(rect);
            region.text(0, 0, line, 37);
            region.text_mapped(0, 0, line, 37);
            region.patch_chars(0, &[(0, 4)], Patch::background([64, 61, 57]));
            region.fill_background(0, 0, 37, [38, 38, 38]);
            region.pulse(0, 0, 4, [64, 61, 57], 1.0);
            region.clear_row(0);
        }
    });
    assert_eq!(count, 0);
}
#[test]
fn optional_source_search_uses_shared_faces_and_resource_proof_without_pointer_hits() {
    use crate::render::provenance::{Kind, Run};
    use std::sync::Arc;
    let resource = crate::resource::ResourceData::new("éfoo bar".as_bytes().to_vec(), None);
    let snapshot = super::super::cell_map::Snapshot::Literal {
        display: resource.bytes.clone(),
        raw: resource.clone(),
    };
    let mut canvas = Canvas::new(20, 2);
    canvas.source_search = Some(Arc::new(super::super::search_ui::SourceHighlights {
        resource: resource.clone(),
        spans: vec![(2, 5, true), (6, 9, false)],
    }));
    canvas.text_mapped(0, 0, "éfoo bar", 20);
    canvas.capture_search(0, &snapshot, |runs| {
        runs.push(Run {
            kind: Kind::Copied,
            rendered: 0..9,
            source: 0..9,
        })
    });
    assert_eq!(
        canvas.palette.rgb_of(canvas.row(0)[1].bg),
        super::super::faces::SEARCH_CURRENT_MATCH.bg
    );
    assert_eq!(
        canvas.palette.rgb_of(canvas.row(0)[5].bg),
        super::super::faces::SEARCH_MATCH.bg
    );
    assert_eq!(canvas.row_text(0).trim_end(), "éfoo bar");
    // Equal text in a different immutable resource does not grant correspondence.
    let unrelated = crate::resource::ResourceData::new("éfoo bar".as_bytes().to_vec(), None);
    let other = super::super::cell_map::Snapshot::Literal {
        display: unrelated.bytes.clone(),
        raw: unrelated,
    };
    canvas.text_mapped(1, 0, "éfoo bar", 20);
    canvas.capture_search(1, &other, |runs| {
        runs.push(Run {
            kind: Kind::Copied,
            rendered: 0..9,
            source: 0..9,
        })
    });
    assert_eq!(canvas.palette.rgb_of(canvas.row(1)[1].bg), None);
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..20 {
            canvas.text_mapped(0, 0, "éfoo bar", 20);
            canvas.capture_search(0, &snapshot, |runs| {
                runs.push(Run {
                    kind: Kind::Copied,
                    rendered: 0..9,
                    source: 0..9,
                })
            });
        }
    });
    assert_eq!(allocations, 0);
    canvas.source_search = None;
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..20 {
            canvas.capture_search(0, &snapshot, |_| {
                panic!("absent option must not prepare provenance")
            });
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn elided_text_reports_its_text_end_before_the_ellipsis() {
    let mut canvas = canvas(10);
    let fitted = canvas.text_mapped_elided_ends(0, 1, "abc", 4);
    assert_eq!(
        fitted,
        ElidedEnds {
            text: 4,
            painted: 4
        }
    );
    let cut = canvas.text_mapped_elided_ends(0, 1, "abcdef", 4);
    assert_eq!(
        cut,
        ElidedEnds {
            text: 4,
            painted: 5
        }
    );
    assert_eq!(canvas.row_text(0).trim_end(), " abc…");
    let wide = canvas.text_mapped_elided_ends(0, 1, "ab漢cd", 4);
    assert_eq!(
        wide,
        ElidedEnds {
            text: 3,
            painted: 4
        }
    );
    assert_eq!(canvas.row_text(0).trim_end(), " ab…");
}
