//! Path fitting and faces, file name hits and the warm cache.

use super::support::ModelineFixture;
use crate::glyph_width::visible_width;

use std::path::Path;

fn test_modeline(path: &str, columns: usize) -> String {
    crate::tui::modeline(&ModelineFixture { path }, columns)
}

#[test]
fn modeline_is_full_width_and_distinguishes_path_faces() {
    crate::test_fixtures::activate_catalog_faces();
    let footer = test_modeline("notes/example.org", 80);
    assert_eq!(visible_width(&footer), 79);
    assert!(footer.contains("\x1b[48;2;34;34;34m"));
    assert!(!footer.contains("\x1b[53m"));
    assert!(footer.contains("\x1b[38;2;197;123;219m "));
    assert!(footer.contains("\x1b[38;2;160;160;160mnotes/\x1b[1;38;2;231;231;231mexample.org"));
    assert!(!footer.contains("\x1b[7m"));
    let plain = pere_text::strip_ansi(&footer);
    assert!(plain.starts_with(" notes/example.org"));
    assert!(!plain.contains("28/50"));
    assert!(!plain.contains("2026-09-26 10:30"));
    assert!(!plain.contains('◆'));
    assert!(!plain.contains(" Org "));
    assert_eq!(
        crate::tui::modeline_file_label("notes/cards/C1222/index.org", 18, true),
        "C1222/index.org"
    );
    assert_eq!(
        crate::tui::modeline_file_label("notes/cards/C1222/index.org", 12, true),
        "C1222/index"
    );
    assert_eq!(
        crate::tui::modeline_file_label("notes/C1234/background/index.org", 20, true),
        "C1234/index.org"
    );
    assert_eq!(
        crate::tui::modeline_file_label("notes/cards/C1222/c1222-plan.org", 20, true),
        "c1222-plan.org"
    );
    assert_eq!(
        crate::tui::modeline_file_label("notes/team/readme.org", 12, true),
        "readme.org"
    );
}

#[test]
fn kept_modeline_follows_path_mode_and_width_without_allocating() {
    use crate::alloc_count::count_allocations;
    let mut kept = crate::tui::ModelineCache::default();
    let org = crate::mode::mode_for(Path::new("notes/example.org"));
    let rust = crate::mode::mode_for(Path::new("src/main.rs"));
    for (path, mode, columns) in [
        ("notes/example.org", org, 80),
        ("notes/example.org", org, 40),
        ("notes/other.org", org, 40),
        ("src/main.rs", rust, 40),
        ("src/main.rs", rust, 12),
    ] {
        assert_eq!(
            kept.text(path, mode, columns, false, ""),
            test_modeline(path, columns),
            "{path} at {columns}"
        );
        // Unchanged, the next frame reuses the text.
        let (text, count) = count_allocations(|| kept.text(path, mode, columns, false, "").len());
        assert_eq!(text, test_modeline(path, columns).len());
        assert_eq!(count, 0, "{path} at {columns}");
    }
}

#[test]
fn modeline_compacts_current_year_filename_only_when_needed() {
    let year = crate::tui::local_time::now().year();
    let path = format!("notes/{year}-09-25-architecture.org");
    let compact = "..09-25-architecture.org";
    assert_eq!(
        crate::tui::modeline_file_label(&path, path.len(), true),
        path
    );
    assert_eq!(
        crate::tui::modeline_file_label(&path, compact.len(), true),
        compact
    );
    let older = format!("{}-09-25-architecture.org", year - 1);
    assert!(crate::tui::compact_current_year_prefix(&older).is_none());
}

#[test]
fn modeline_uses_available_width_for_filename_without_mtime() {
    let year = crate::tui::local_time::now().year();
    let path = format!("notes/{year}-09-25-architecture-review.org");
    let line = pere_text::strip_ansi(&test_modeline(&path, 50));
    assert_eq!(visible_width(&line), 49);
    assert!(line.starts_with(&format!(" {path}")));
    assert!(!line.contains("09-26 12:00"));
}

#[test]
fn modeline_glyphs_follow_file_type_and_yield_to_narrow_paths() {
    crate::test_fixtures::activate_catalog_faces();
    // The icon is the buffer's mode's, whatever its label says.
    let log = pere_text::strip_ansi(&crate::tui::modeline(
        &ModelineFixture {
            path: crate::mode::LOG_PATH,
        },
        40,
    ));
    assert!(log.starts_with("󰍩 "), "{log}");
    // The mode's name sits at the right end while it fits.
    let wide = pere_text::strip_ansi(&test_modeline("notes/card.org", 40));
    assert!(wide.ends_with(" (Org) "), "{wide:?}");
    assert_eq!(visible_width(&wide), 39);
    let rust = pere_text::strip_ansi(&test_modeline("src/main.rs", 40));
    assert!(rust.ends_with(" (Rust) "), "{rust:?}");
    let narrow = pere_text::strip_ansi(&test_modeline("notes/card.org", 16));
    assert!(!narrow.contains("(Org)"), "{narrow:?}");
    assert_eq!(
        crate::mode::mode_for(Path::new("src/main.rs")).icon().glyph,
        ""
    );
    assert_eq!(
        crate::mode::mode_for(Path::new("README.md")).icon().glyph,
        ""
    );
    assert_eq!(
        crate::mode::mode_for(Path::new("notes/card.org"))
            .icon()
            .glyph,
        ""
    );
    assert_eq!(
        crate::mode::mode_for(Path::new("README.md")).icon().face.fg,
        Some([221, 221, 221])
    );
    let narrow = pere_text::strip_ansi(&test_modeline("x.rs", 5));
    assert!(!narrow.contains(''));
}

#[test]
fn modified_label_omits_current_year_and_old_time() {
    let at = |year, month, day, hour, minute| {
        jiff::civil::date(year, month, day)
            .at(hour, minute, 0, 0)
            .to_zoned(jiff::tz::TimeZone::UTC)
            .unwrap()
    };
    let now = at(2026, 9, 26, 12, 0);
    assert_eq!(
        crate::tui::format_modified_label(&at(2026, 9, 26, 9, 5), &now),
        "09-26 09:05"
    );
    assert_eq!(
        crate::tui::format_modified_label(&at(2026, 9, 24, 9, 5), &now),
        "09-24 09:05"
    );
    assert_eq!(
        crate::tui::format_modified_label(&at(2026, 9, 23, 9, 5), &now),
        "09-23"
    );
    assert_eq!(
        crate::tui::format_modified_label(&at(2025, 9, 23, 9, 5), &now),
        "2025-09-23"
    );
    assert_eq!(
        crate::tui::format_modified_label(&at(2025, 12, 31, 9, 5), &at(2026, 1, 1, 12, 0)),
        "2025-12-31 09:05"
    );
}
