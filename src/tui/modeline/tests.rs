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
    for mode in [
        &crate::document::mode::ORG_MODE,
        &pere_lang::modes::RUST_MODE,
    ] {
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
    let mode = &crate::document::mode::ORG_MODE;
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
    struct Stale(&'static pere_core::mode::MajorMode);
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
    for mode in [
        &crate::document::mode::ORG_MODE,
        &pere_lang::modes::RUST_MODE,
    ] {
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
            assert!(
                !pere_text::strip_ansi(cache.text(
                    buffer.modeline_path(),
                    mode,
                    columns,
                    false,
                    ""
                ))
                .contains("(stale)")
            );
        }
    }
}

#[test]
fn minor_mode_lighters_follow_the_mode_name_when_they_fit() {
    let mode = &crate::document::mode::ORG_MODE;
    let mut cache = ModelineCache::default();
    let wide = pere_text::strip_ansi(cache.text("notes.org", mode, 100, false, "Survey 3/10"));
    assert!(wide.ends_with("(Org Survey 3/10) "), "{wide}");
    let narrow = pere_text::strip_ansi(cache.text("notes.org", mode, 24, false, "Survey 3/10"));
    assert!(narrow.ends_with("(Org) "), "{narrow}");
    let plain = pere_text::strip_ansi(cache.text("notes.org", mode, 100, false, ""));
    assert!(plain.ends_with("(Org) "), "{plain}");
}

#[test]
fn resource_path_layout_hover_and_warm_paint() {
    let mut cache = ModelineCache::default();
    let path = std::path::Path::new("/example/src/file.org");
    let options = ModelineOptions {
        resource_path: Some(path),
        ..ModelineOptions::default()
    };
    let wide = pere_text::strip_ansi(cache.text_with_options(
        "file.org",
        &crate::document::mode::ORG_MODE,
        100,
        options,
    ));
    assert!(wide.contains("/example/src/file.org"));
    let start = cache
        .segments
        .targets
        .iter()
        .find(|target| {
            target.directory == std::path::Path::new("/example/src") && target.is_directory
        })
        .unwrap()
        .start;
    assert!(cache.hover_at(Some(start)));
    assert!(!cache.hover_at(Some(start)));
    let hovered = cache
        .text_with_options("file.org", &crate::document::mode::ORG_MODE, 100, options)
        .to_owned();
    let mut canvas = crate::tui::canvas::Canvas::new(100, 1);
    canvas.text(0, 0, &hovered, 100);
    let row = canvas.row(0);
    for cell in &row[start..start + 3] {
        assert_ne!(cell.attrs & pere_render::Face::BOLD, 0);
    }
    assert_eq!(row[start - 1].attrs & pere_render::Face::BOLD, 0);
    assert_eq!(row[start + 3].attrs & pere_render::Face::BOLD, 0);
    assert_ne!(row[start].fg, row[start + 4].fg);
    // Directory icons start bold: their face must not leak into path cells.
    let mut directory_cache = ModelineCache::default();
    let baseline = directory_cache
        .text_with_options("src/file.org", &crate::mode::DIRECTORY_MODE, 54, options)
        .to_owned();
    let directory_start = directory_cache
        .segments
        .targets
        .iter()
        .find(|target| target.is_directory)
        .unwrap()
        .start;
    let mut baseline_canvas = crate::tui::canvas::Canvas::new(54, 1);
    baseline_canvas.text(0, 0, &baseline, 54);
    assert_eq!(
        baseline_canvas.row(0)[directory_start].attrs & pere_render::Face::BOLD,
        0
    );
    assert!(directory_cache.hover_at(Some(directory_start)));
    let highlight = directory_cache.text_with_options(
        "src/file.org",
        &crate::mode::DIRECTORY_MODE,
        54,
        options,
    );
    let mut highlight_canvas = crate::tui::canvas::Canvas::new(54, 1);
    highlight_canvas.text(0, 0, highlight, 54);
    assert_ne!(
        highlight_canvas.row(0)[directory_start].attrs & pere_render::Face::BOLD,
        0
    );

    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        cache.text_with_options("file.org", &crate::document::mode::ORG_MODE, 100, options);
    });
    assert_eq!(allocations, 0);
    assert!(cache.hover_at(None));
    let narrow = pere_text::strip_ansi(cache.text_with_options(
        "file.org",
        &crate::document::mode::ORG_MODE,
        54,
        options,
    ));
    assert!(!narrow.contains("/example/src"));
    assert!(narrow.contains("file.org"));
    let narrow = cache.text_with_options(
        "src/file.org",
        &crate::document::mode::ORG_MODE,
        54,
        options,
    );
    let mut phone = crate::tui::canvas::Canvas::new(54, 1);
    phone.text(0, 0, narrow, 54);
    let directory = cache
        .segments
        .targets
        .iter()
        .find(|target| target.is_directory)
        .unwrap();
    let filename = cache
        .segments
        .targets
        .iter()
        .find(|target| !target.is_directory)
        .unwrap();
    assert_ne!(
        phone.row(0)[directory.start].fg,
        phone.row(0)[filename.start].fg
    );
}

#[test]
fn path_targets_follow_the_bound_mouse_command() {
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    let mut cache = ModelineCache::default();
    let path = std::path::Path::new("/example/src/file.org");
    cache.text_with_options(
        "file.org",
        &crate::document::mode::ORG_MODE,
        100,
        ModelineOptions {
            resource_path: Some(path),
            ..ModelineOptions::default()
        },
    );
    let mut map = crate::tui::keymap::Keymap::document_defaults(crate::test_fixtures::catalog());
    map.set_modes(&crate::document::mode::ORG_MODE, &[]);
    for target in &cache.segments.targets {
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: target.start as u16,
            row: 0,
            modifiers: KeyModifiers::NONE,
        };
        assert_eq!(
            map.mouse_command_for(
                &crate::document::mode::ORG_MODE,
                &[],
                crate::tui::keymap::PointerArea::ModelineFilename,
                click
            ),
            Some(crate::tui::keymap::Command::ModelineOpenPath)
        );
        assert_eq!(
            cache.target(usize::from(click.column)).unwrap().directory,
            target.directory
        );
        let motion = MouseEvent {
            kind: MouseEventKind::Moved,
            ..click
        };
        assert_eq!(
            map.mouse_command_for(
                &crate::document::mode::ORG_MODE,
                &[],
                crate::tui::keymap::PointerArea::ModelineFilename,
                motion
            ),
            Some(crate::tui::keymap::Command::ModelineHoverPath)
        );
    }
}

#[test]
fn retained_resource_identity_invalidates_the_path_without_warm_allocations() {
    let first = crate::resource::ResourceData::from_file(
        Vec::new(),
        None,
        std::path::Path::new("/first/file.org"),
    );
    let second = crate::resource::ResourceData::from_file(
        Vec::new(),
        None,
        std::path::Path::new("/second/file.org"),
    );
    let mut cache = ModelineCache::default();
    let options = ModelineOptions {
        resource: Some(&first),
        ..ModelineOptions::default()
    };
    let text = pere_text::strip_ansi(cache.text_with_options(
        "file.org",
        &crate::document::mode::ORG_MODE,
        100,
        options,
    ));
    assert!(text.contains("/first/file.org"));
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        cache.text_with_options("file.org", &crate::document::mode::ORG_MODE, 100, options);
    });
    assert_eq!(allocations, 0);
    let text = pere_text::strip_ansi(cache.text_with_options(
        "file.org",
        &crate::document::mode::ORG_MODE,
        100,
        ModelineOptions {
            resource: Some(&second),
            ..ModelineOptions::default()
        },
    ));
    assert!(text.contains("/second/file.org"));
}

#[test]
fn historical_revision_is_visible_and_never_a_path_target() {
    let path = std::path::Path::new("/example/src/file.org");
    let live = crate::resource::ResourceData::from_file(Vec::new(), None, path);
    let historical =
        crate::resource::ResourceData::from_file(Vec::new(), Some("abc12345".to_owned()), path);
    let mut cache = ModelineCache::default();
    for (resource, label, suffix) in [
        (&live, "file.org", ""),
        (&historical, "file.org@abc12345", "@abc12345"),
    ] {
        let options = ModelineOptions {
            resource: Some(resource),
            ..ModelineOptions::default()
        };
        for width in [100, 54] {
            let rendered = cache
                .text_with_options(label, &crate::document::mode::ORG_MODE, width, options)
                .to_owned();
            let plain = pere_text::strip_ansi(&rendered);
            let expected = if width == 100 {
                "/example/src/file.org"
            } else {
                "file.org"
            };
            assert!(plain.contains(&format!("{expected}{suffix}")), "{plain}");
            if !suffix.is_empty() {
                let start = visible_width(&plain[..plain.find(suffix).unwrap()]);
                let mut canvas = crate::tui::canvas::Canvas::new(width, 1);
                canvas.text(0, 0, &rendered, width);
                assert_eq!(canvas.row(0)[start - 1].fg, canvas.row(0)[start].fg);
                assert_eq!(canvas.row(0)[start - 1].attrs, canvas.row(0)[start].attrs);
                assert!(cache.target(start - 1).is_some());
                for column in start..start + visible_width(suffix) {
                    assert!(cache.target(column).is_none(), "revision column {column}");
                }
            }
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                cache.text_with_options(label, &crate::document::mode::ORG_MODE, width, options);
            });
            assert_eq!(allocations, 0);
        }
    }
}

#[test]
fn full_path_budget_includes_revision_and_truncated_revision_has_no_target() {
    let path = std::path::Path::new("/example/a-long-directory/file.org");
    let revision = "0123456789abcdef0123456789abcdef";
    let resource =
        crate::resource::ResourceData::from_file(Vec::new(), Some(revision.to_owned()), path);
    let label = format!("file.org@{revision}");
    let mut cache = ModelineCache::default();
    let options = ModelineOptions {
        resource: Some(&resource),
        ..ModelineOptions::default()
    };
    let plain = pere_text::strip_ansi(cache.text_with_options(
        &label,
        &crate::document::mode::ORG_MODE,
        65,
        options,
    ));
    assert!(plain.contains(&label), "{plain}");
    assert!(!plain.contains("/example/a-long-directory/"), "{plain}");
    let plain = pere_text::strip_ansi(cache.text_with_options(
        &label,
        &crate::document::mode::ORG_MODE,
        16,
        options,
    ));
    assert!(plain.contains("file"), "{plain}");
    let filename = cache
        .segments
        .targets
        .iter()
        .find(|target| !target.is_directory)
        .unwrap();
    assert_eq!(filename.directory, path.parent().unwrap());
    if let Some(suffix) = plain.find('@') {
        let start = visible_width(&plain[..suffix]);
        for column in start..start + visible_width(plain[suffix..].trim_end()) {
            assert!(
                cache.target(column).is_none(),
                "truncated revision column {column}"
            );
        }
    }
    if let Some(ellipsis) = plain.find('…') {
        assert!(cache.target(visible_width(&plain[..ellipsis])).is_none());
    }
}

#[test]
fn cache_refreshes_when_only_the_explicit_icon_changes() {
    let mut cache = ModelineCache::default();
    let mode = &crate::mode::DIRECTORY_MODE;
    let file = crate::mode::listing_icon(Path::new("selected.rs"), false);
    let directory = crate::mode::listing_icon(Path::new("selected.rs"), true);
    for icon in [file, directory, file] {
        let text = cache.text_with_options(
            "selected.rs",
            mode,
            54,
            ModelineOptions {
                icon: Some(icon),
                ..ModelineOptions::default()
            },
        );
        assert!(pere_text::strip_ansi(text).starts_with(icon.glyph));
    }
}
