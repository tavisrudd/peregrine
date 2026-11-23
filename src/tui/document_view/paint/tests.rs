use super::*;

#[test]
fn typed_cached_faces_follow_glyph_geometry_and_preserve_other_channels() {
    let mut canvas = Canvas::new(54, 3);
    let spans = [crate::document::mode::RowFace {
        background: None,
        start: 1,
        end: 4,
        face: faces::LINK,
    }];
    let text = "\x1b[38;2;17;19;23;48;2;1;2;3;4ma界e\u{301}⠿z\x1b[0m";
    let rect = canvas::Rect {
        x: 2,
        y: 1,
        width: 50,
        height: 1,
    };
    let original = {
        let mut region = canvas.region(rect);
        region.text_mapped(0, 0, text, 50);
        region.row(0)[0]
    };
    {
        let mut region = canvas.region(rect);
        paint_row_faces(&mut region, 0, &spans);
        for column in 1..=3 {
            assert_ne!(region.row(0)[column].fg, original.fg);
            assert_eq!(region.row(0)[column].bg, original.bg);
            assert_eq!(region.row(0)[column].attrs, original.attrs);
        }
        assert_eq!(region.row(0)[0].fg, original.fg);
        assert_eq!(region.row(0)[4].fg, original.fg);
        // Later ordinary effects retain their own background precedence.
        let foreground = region.row(0)[1].fg;
        region.patch(
            0,
            1,
            4,
            canvas::Patch {
                bg: Some([31, 37, 41]),
                ..canvas::Patch::default()
            },
        );
        assert_eq!(region.row(0)[1].fg, foreground);
        assert_ne!(region.row(0)[1].bg, original.bg);
    }
    // Warm decoder, palette, mapping and typed span consumption once.
    for _ in 0..2 {
        let mut region = canvas.region(rect);
        region.text_mapped(0, 0, text, 50);
        paint_row_faces(&mut region, 0, &spans);
    }
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            let mut region = canvas.region(rect);
            region.text_mapped(0, 0, text, 50);
            paint_row_faces(&mut region, 0, &spans);
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn named_event_foreground_and_band_background_retheme_without_rebuilding_ranges() {
    let (themes, errors) = crate::tui::theme::parse_faces_file(
        r##"
[themes.first]
stats-key = { fg = "#123456" }
org-block = { bg = "#234567" }
[themes.second]
stats-key = { fg = "#345678" }
org-block = { bg = "#456789" }
"##,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let spans = [crate::document::mode::RowFace {
        start: 1,
        end: 3,
        face: faces::STATS_KEY,
        background: Some(faces::ORG_BLOCK),
    }];
    let rect = canvas::Rect {
        x: 2,
        y: 1,
        width: 50,
        height: 1,
    };
    let mut canvas = Canvas::new(54, 3);
    let draw = |canvas: &mut Canvas| {
        let mut region = canvas.region(rect);
        region.text_mapped(0, 0, "a⠿⠇z", 50);
        paint_row_faces(&mut region, 0, &spans);
    };
    crate::tui::theme::activate_stack(
        &themes,
        &crate::tui::theme::ThemeStack::default().with_base(Some("first")),
    );
    draw(&mut canvas);
    let first = canvas.row(1)[3];
    assert_ne!(first.fg, canvas.row(1)[2].fg);
    assert_ne!(first.bg, canvas.row(1)[2].bg);
    crate::tui::theme::activate_stack(
        &themes,
        &crate::tui::theme::ThemeStack::default().with_base(Some("second")),
    );
    draw(&mut canvas);
    let second = canvas.row(1)[3];
    assert_ne!(first.fg, second.fg);
    assert_ne!(first.bg, second.bg);
    {
        let mut region = canvas.region(rect);
        region.patch_chars(
            0,
            &[(1, 3)],
            canvas::Patch {
                bg: faces::SEARCH_MATCH.bg,
                ..canvas::Patch::default()
            },
        );
        assert_eq!(region.row(0)[1].fg, second.fg);
        assert_ne!(region.row(0)[1].bg, second.bg);
    }
    draw(&mut canvas);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            draw(&mut canvas);
        }
    });
    assert_eq!(allocations, 0);
    faces::activate(&[]);
}
