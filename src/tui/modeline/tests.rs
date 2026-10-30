use super::*;

#[test]
fn selection_metadata_does_not_extend_filename_hitbox() {
    struct Selection;
    impl ModelineData for Selection {
        fn modeline_path(&self) -> &str {
            "chosen.rs"
        }
        fn modeline_mode(&self) -> &'static MajorMode {
            &crate::mode::DIRECTORY_MODE
        }
        fn modeline_details(&self) -> &str {
            "0640 2026-10-07 12:30"
        }
    }
    let mut cache = ModelineCache::default();
    for width in [54, 100] {
        let row = pere_text::strip_ansi(cache.text_with_options(
            Selection.modeline_path(),
            Selection.modeline_mode(),
            width,
            ModelineOptions {
                details: Selection.modeline_details(),
                show_major_mode_name: false,
                ..ModelineOptions::default()
            },
        ));
        let details = row.find("0640").unwrap();
        assert!(!modeline_filename_hit(
            &Selection,
            width,
            2,
            visible_width(&row[..details]),
            2
        ));
        assert!(modeline_filename_hit(&Selection, width, 2, 3, 2));
    }
}

#[test]
fn selection_details_fit_and_warm_modeline_allocates_nothing() {
    let mut cache = ModelineCache::default();
    for width in (0..16).chain([54, 100]) {
        let details = "0644 2026-10-07 12:30";
        let plain = pere_text::strip_ansi(cache.text_with_details(
            "chosen.rs",
            &crate::mode::DIRECTORY_MODE,
            width,
            false,
            "",
            details,
        ));
        assert!(
            visible_width(&plain) <= width.saturating_sub(1),
            "{width}: {plain}"
        );
        if width >= 54 {
            assert!(plain.contains(details));
        }
        let (_, count) = crate::alloc_count::count_allocations(|| {
            for _ in 0..20 {
                cache.text_with_details(
                    "chosen.rs",
                    &crate::mode::DIRECTORY_MODE,
                    width,
                    false,
                    "",
                    details,
                );
            }
        });
        assert_eq!(count, 0);
    }
}

#[test]
fn directory_modeline_hides_only_its_mode_caption_and_keeps_metadata() {
    let directory = &crate::mode::DIRECTORY_MODE;
    let mut cache = ModelineCache::default();
    let options = ModelineOptions {
        details: "0644 2026-10-07 12:30",
        show_major_mode_name: false,
        ..ModelineOptions::default()
    };

    for width in (0..=16).chain([54, 100]) {
        let plain = pere_text::strip_ansi(cache.text_with_options(
            "src/selected.rs",
            directory,
            width,
            options,
        ));
        assert!(
            visible_width(&plain) <= width.saturating_sub(1),
            "{width}: {plain}"
        );
        assert!(!plain.contains("(Directory)"), "{width}: {plain}");
        if width >= 54 {
            assert!(plain.contains("0644 2026-10-07 12:30"), "{width}: {plain}");
            assert!(plain.contains("selected.rs"), "{width}: {plain}");
        }

        let (_, count) = crate::alloc_count::count_allocations(|| {
            for _ in 0..20 {
                cache.text_with_options("src/selected.rs", directory, width, options);
            }
        });
        assert_eq!(count, 0, "warm width {width}");

        // Changing only the presentation option must invalidate the cache.
        let ordinary = pere_text::strip_ansi(cache.text_with_options(
            "src/selected.rs",
            directory,
            width,
            ModelineOptions {
                show_major_mode_name: true,
                ..options
            },
        ));
        if width >= 54 {
            assert!(ordinary.contains("(Directory)"), "{width}: {ordinary}");
        }
    }
}

#[test]
fn ordinary_mode_names_and_minor_lighters_keep_default_presentation() {
    let mut cache = ModelineCache::default();
    for mode in [&crate::mode::ORG_MODE, &crate::mode::RUST_MODE] {
        let plain = pere_text::strip_ansi(cache.text("notes.org", mode, 100, false, ""));
        assert!(plain.contains(mode.label), "{plain}");
    }
    for width in (0..=16).chain([54, 100]) {
        let plain = pere_text::strip_ansi(cache.text_with_options(
            "selected.rs",
            &crate::mode::DIRECTORY_MODE,
            width,
            ModelineOptions {
                minor: "Survey 3/10",
                show_major_mode_name: false,
                ..ModelineOptions::default()
            },
        ));
        assert!(!plain.contains("()"), "{width}: {plain}");
        assert!(!plain.contains("Directory"), "{width}: {plain}");
        if width >= 54 {
            assert!(plain.contains("Survey 3/10"), "{width}: {plain}");
        }
    }
}

#[test]
fn formatted_modeline_keeps_glyph_and_name_fit_boundaries() {
    let mode = &crate::mode::ORG_MODE;
    let glyph = mode.icon().glyph;
    let threshold = visible_width(glyph) + 6;
    for columns in [threshold - 1, threshold, threshold + 1] {
        let (label, _) = modeline_parts("x", mode, columns);
        assert_eq!(
            pere_text::strip_ansi(&label).starts_with(glyph),
            columns >= threshold
        );
    }
    let mut first = None;
    for columns in 0..30 {
        let mut output = String::new();
        write_modeline_default(&mut output, "界.org", mode, columns);
        let text = pere_text::strip_ansi(&output);
        let (_, padding) = modeline_parts("界.org", mode, columns);
        assert_eq!(
            text.contains("(Org)"),
            padding >= visible_width(mode.label) + 4
        );
        if text.contains("(Org)") && first.is_none() {
            first = Some(columns);
        }
        assert!(visible_width(&text) <= columns.saturating_sub(1));
    }
    assert!(first.is_some());
}
#[test]
fn stale_marker_fits_shared_widths_and_is_not_a_filename_hit() {
    struct Stale(&'static crate::mode::MajorMode);
    impl ModelineData for Stale {
        fn modeline_path(&self) -> &str {
            "some/directory/long_Unicode_中_filename.rs"
        }
        fn modeline_mode(&self) -> &'static MajorMode {
            self.0
        }
        fn modeline_stale(&self) -> bool {
            true
        }
    }
    for mode in [&crate::mode::ORG_MODE, &crate::mode::RUST_MODE] {
        let buffer = Stale(mode);
        for columns in (0..=16).chain([31, 54, 69, 100]) {
            let output = modeline(&buffer, columns);
            let plain = pere_text::strip_ansi(&output);
            assert!(
                visible_width(&plain) <= columns.saturating_sub(1),
                "{columns}: {plain}"
            );
            if columns >= 9 {
                let marker = plain.find(" (stale)").unwrap();
                let column = visible_width(&plain[..marker]);
                assert!(!modeline_filename_hit(&buffer, columns, 2, column, 2));
                if column > 0 {
                    assert!(modeline_filename_hit(&buffer, columns, 2, column - 1, 2));
                }
            }
            let mut cache = ModelineCache::default();
            cache.text(buffer.modeline_path(), mode, columns, false, "");
            assert_eq!(
                cache.text(buffer.modeline_path(), mode, columns, true, ""),
                output
            );
            let (_, count) = crate::alloc_count::count_allocations(|| {
                cache
                    .text(buffer.modeline_path(), mode, columns, true, "")
                    .len()
            });
            assert_eq!(count, 0);
            assert!(!pere_text::strip_ansi(cache.text(
                buffer.modeline_path(),
                mode,
                columns,
                false,
                ""
            ))
            .contains("(stale)"));
        }
    }
}

#[test]
fn minor_mode_lighters_follow_the_mode_name_when_they_fit() {
    let mode = &crate::mode::ORG_MODE;
    let mut cache = ModelineCache::default();
    let wide = pere_text::strip_ansi(cache.text("notes.org", mode, 100, false, "Survey 3/10"));
    assert!(wide.ends_with("(Org Survey 3/10) "), "{wide}");
    let narrow = pere_text::strip_ansi(cache.text("notes.org", mode, 24, false, "Survey 3/10"));
    assert!(narrow.ends_with("(Org) "), "{narrow}");
    let plain = pere_text::strip_ansi(cache.text("notes.org", mode, 100, false, ""));
    assert!(plain.ends_with("(Org) "), "{plain}");
}
