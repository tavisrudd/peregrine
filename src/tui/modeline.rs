//! Shared modeline formatting and the cache retained by each view.

use super::label::{label_width, shorten_label};
use super::window::{IconLabelRequest, ResponsivePolicy};
use super::{faces, visible_width};
use crate::mode::MajorMode;
use crate::paths::display_path;
use chrono::{Datelike, Local};
use std::path::Path;

/// The modeline name of a buffer, from its identity: the major mode's
/// buffer name, else the display path with `@revision` for an old revision.
/// Document and source views share it.
pub(crate) fn buffer_label(
    major_mode: &'static MajorMode,
    path: &Path,
    revision: Option<&str>,
) -> String {
    let label = if let Some(name) = major_mode.buffer_name(path) {
        name
    } else if let Some(revision) = revision {
        format!("{}@{revision}", display_path(path))
    } else {
        display_path(path)
    };
    ov_text::sanitize_label_owned(label)
}

/// Capture provider naming with the immutable resource, not a UI-time lookup.
pub(crate) fn resource_label(
    major_mode: &'static MajorMode,
    path: &Path,
    revision: Option<&str>,
    resource: &crate::resource::ResourceData,
) -> String {
    match (resource.name.as_deref(), revision) {
        (Some(name), Some(revision)) => format!("{name}@{revision}"),
        (Some(name), None) => name.to_owned(),
        (None, _) => buffer_label(major_mode, path, revision),
    }
}

/// The modeline's path label, compacted to `max_width`. A document mode's
/// file (`drop_extension`) may lose its extension first, since the icon and
/// the mode name already say what it is.
pub(super) fn modeline_file_label(path: &str, max_width: usize, drop_extension: bool) -> String {
    if label_width(path) <= max_width {
        return path.to_owned();
    }
    if max_width == 0 {
        return String::new();
    }
    let basename = path.rsplit('/').next().unwrap_or(path);
    let id_parent = if card_id_token(basename).is_some() {
        None
    } else {
        path.rsplit_once('/')
            .and_then(|(directory, _)| directory.rsplit('/').find_map(card_id_token))
    };
    let prefix = id_parent.map_or(String::new(), |id| format!("{id}/"));
    let compact = format!("{prefix}{basename}");
    if label_width(&compact) <= max_width {
        return compact;
    }
    let dated = compact_current_year_prefix(basename);
    if let Some(dated) = &dated {
        let compact = format!("{prefix}{dated}");
        if label_width(&compact) <= max_width {
            return compact;
        }
    }
    let basename = dated.as_deref().unwrap_or(basename);
    let basename = basename
        .rsplit_once('.')
        .filter(|(stem, _)| drop_extension && !stem.is_empty())
        .map_or(basename, |(stem, _)| stem);
    let compact = format!("{prefix}{basename}");
    if label_width(&compact) <= max_width {
        return compact;
    }
    if !prefix.is_empty() && label_width(&prefix) < max_width {
        return format!(
            "{prefix}{}",
            shorten_label(basename, max_width.saturating_sub(label_width(&prefix)))
        );
    }
    shorten_label(basename, max_width)
}

fn card_id_token(text: &str) -> Option<&str> {
    let bytes = text.as_bytes();
    for (start, byte) in bytes.iter().enumerate() {
        if !matches!(byte, b'C' | b'c') || start > 0 && bytes[start - 1].is_ascii_alphanumeric() {
            continue;
        }
        let mut end = start + 1;
        while end < bytes.len() && bytes[end].is_ascii_digit() {
            end += 1;
        }
        if end - start >= 4 && (end == bytes.len() || !bytes[end].is_ascii_alphanumeric()) {
            return Some(&text[start..end]);
        }
    }
    None
}

pub(super) fn compact_current_year_prefix(basename: &str) -> Option<String> {
    let prefix = basename.as_bytes().get(..11)?;
    if prefix[4] != b'-'
        || prefix[7] != b'-'
        || prefix[10] != b'-'
        || !prefix[..4].iter().all(u8::is_ascii_digit)
        || !prefix[5..7].iter().all(u8::is_ascii_digit)
        || !prefix[8..10].iter().all(u8::is_ascii_digit)
        || basename[..4].parse::<i32>().ok()? != Local::now().year()
    {
        return None;
    }
    Some(format!("..{}", &basename[5..]))
}

pub(super) trait ModelineData {
    fn modeline_path(&self) -> &str;
    /// The buffer's major mode, whose icon the modeline shows.
    fn modeline_mode(&self) -> &'static MajorMode;
    fn modeline_stale(&self) -> bool {
        false
    }
    fn modeline_details(&self) -> &str {
        ""
    }
}

#[cfg(test)]
fn modeline_parts(path: &str, mode: &'static MajorMode, columns: usize) -> (String, usize) {
    modeline_parts_with_status(path, mode, columns, false)
}
const STALE: &str = " (stale)";

/// Immutable presentation choices for the shared modeline formatter.
#[derive(Clone, Copy)]
pub(super) struct ModelineOptions<'a> {
    pub(super) stale: bool,
    pub(super) minor: &'a str,
    pub(super) details: &'a str,
    pub(super) show_major_mode_name: bool,
}

impl Default for ModelineOptions<'_> {
    fn default() -> Self {
        Self {
            stale: false,
            minor: "",
            details: "",
            show_major_mode_name: true,
        }
    }
}

fn modeline_parts_with_status(
    path: &str,
    mode: &'static MajorMode,
    columns: usize,
    stale: bool,
) -> (String, usize) {
    let crate::mode::Icon {
        glyph,
        face: icon_face,
        ..
    } = mode.icon();
    let request = IconLabelRequest {
        allocated_columns: columns,
        glyph_cells: visible_width(glyph),
    };
    let presentation = if stale {
        ResponsivePolicy::modeline_status_label(request, STALE.len())
    } else {
        ResponsivePolicy::modeline_label(request)
    };
    let show_glyph = presentation.show_glyph;
    let label = modeline_file_label(path, presentation.label_cells, mode.document().is_some());
    let styled_label = if let Some((directory, basename)) = label.rsplit_once('/') {
        format!(
            "{}{directory}/{}{basename}",
            faces::MODELINE_DIRECTORY.ansi,
            faces::MODELINE_FILENAME.ansi
        )
    } else {
        format!("{}{label}", faces::MODELINE_FILENAME.ansi)
    };
    let label = if show_glyph {
        format!("{}{glyph} {styled_label}", icon_face.ansi)
    } else {
        styled_label
    };
    let padding = presentation
        .usable_cells
        .saturating_sub(visible_width(&label));
    (label, padding)
}

/// The modeline: the buffer's icon and path on the left and, when it fits
/// with a space on either side, its major mode's name on the right, as
/// Emacs writes it: `(Org)`.
#[cfg(test)]
pub(super) fn modeline(buffer: &impl ModelineData, columns: usize) -> String {
    let mut output = String::new();
    write_modeline_with_status(
        &mut output,
        buffer.modeline_path(),
        buffer.modeline_mode(),
        columns,
        buffer.modeline_stale(),
        "",
    );
    output
}

/// Writes the modeline of the buffer at `path` in `mode` to `output`.
#[cfg(test)]
fn write_modeline_default(
    output: &mut String,
    path: &str,
    mode: &'static MajorMode,
    columns: usize,
) {
    write_modeline_with_status(output, path, mode, columns, false, "");
}
/// `minor` is the lighters of the buffer's minor modes, written after the
/// major mode's name when they fit, as Emacs writes `(Org Survey 3/10)`.
#[cfg(test)]
fn write_modeline_with_status(
    output: &mut String,
    path: &str,
    mode: &'static MajorMode,
    columns: usize,
    stale: bool,
    minor: &str,
) {
    write_modeline(
        output,
        path,
        mode,
        columns,
        ModelineOptions {
            stale,
            minor,
            ..ModelineOptions::default()
        },
    );
}

fn modeline_detail_allocation(columns: usize, details: &str) -> (&str, usize) {
    let cells = visible_width(details);
    if !details.is_empty() && columns >= cells.saturating_add(12) {
        (details, columns.saturating_sub(cells + 1))
    } else {
        ("", columns)
    }
}

fn write_modeline(
    output: &mut String,
    path: &str,
    mode: &'static MajorMode,
    columns: usize,
    options: ModelineOptions<'_>,
) {
    let (details, columns) = modeline_detail_allocation(columns, options.details);
    let detail_space = if details.is_empty() { "" } else { " " };
    let (path, padding) = modeline_parts_with_status(path, mode, columns, options.stale);
    let status_cells = ResponsivePolicy::modeline_status_cells(
        columns,
        if options.stale { STALE.len() } else { 0 },
    );
    let status = if options.stale && status_cells < STALE.len() {
        std::borrow::Cow::Owned(shorten_label(STALE, status_cells))
    } else {
        std::borrow::Cow::Borrowed(if options.stale { STALE } else { "" })
    };
    let padding = padding.saturating_sub(status_cells);
    let label = if options.show_major_mode_name {
        mode.label
    } else {
        ""
    };
    let space = if options.minor.is_empty() || label.is_empty() {
        ""
    } else {
        " "
    };
    let named = visible_width(label) + space.len() + visible_width(options.minor);
    let label_only_fill = if label.is_empty() {
        None
    } else {
        ResponsivePolicy::modeline_name(padding, visible_width(label))
    };
    let (fill, open, label, space, minor, close) = if label.is_empty() && options.minor.is_empty() {
        (padding, "", "", "", "", "")
    } else if let Some(fill) = ResponsivePolicy::modeline_name(padding, named) {
        (fill, "(", label, space, options.minor, ") ")
    } else if let Some(fill) = label_only_fill {
        (fill, "(", label, "", "", ") ")
    } else {
        (padding, "", "", "", "", "")
    };
    let _ = std::fmt::Write::write_fmt(
        output,
        format_args!(
            "{}{path}{status}\x1b[0m{}{}{:fill$}{open}{label}{space}{minor}{close}{detail_space}{details}\x1b[0m",
            faces::MODELINE_BAR.ansi,
            faces::MODELINE_BAR.ansi,
            faces::MODELINE_DIRECTORY.ansi,
            ""
        ),
    );
}

/// A window's modeline, kept between frames: written again only when the
/// buffer's path label or major mode, the width or the theme changes, so a
/// warm redraw allocates nothing for it. A compacted label's current-year
/// prefix is not a key: at the turn of a year it stays until one of those
/// changes.
#[derive(Default)]
pub(super) struct ModelineCache {
    paint_owner: super::cell_map::PaintOwner,
    revision: u64,
    /// The path label, major mode, width and theme generation `text` was
    /// written for.
    path: String,
    /// The minor-mode lighters `text` was written with.
    minor: String,
    details: String,
    key: Option<(&'static MajorMode, usize, u64, bool, bool)>,
    text: String,
}

impl ModelineCache {
    pub(super) fn paint_identity(&self) -> (super::cell_map::PaintOwner, u64) {
        (self.paint_owner.clone(), self.revision())
    }

    pub(super) fn revision(&self) -> u64 {
        self.revision
    }
    /// The modeline of the buffer at `path` in `mode`, `columns` wide.
    pub(super) fn text(
        &mut self,
        path: &str,
        mode: &'static MajorMode,
        columns: usize,
        stale: bool,
        minor: &str,
    ) -> &str {
        self.text_with_details(path, mode, columns, stale, minor, "")
    }
    pub(super) fn text_with_details(
        &mut self,
        path: &str,
        mode: &'static MajorMode,
        columns: usize,
        stale: bool,
        minor: &str,
        details: &str,
    ) -> &str {
        self.text_with_options(
            path,
            mode,
            columns,
            ModelineOptions {
                stale,
                minor,
                details,
                ..ModelineOptions::default()
            },
        )
    }

    pub(super) fn text_with_options(
        &mut self,
        path: &str,
        mode: &'static MajorMode,
        columns: usize,
        options: ModelineOptions<'_>,
    ) -> &str {
        let generation = faces::generation();
        let current = self
            .key
            .is_some_and(|(shown, width, theme, old_stale, show_mode)| {
                std::ptr::eq(shown, mode)
                    && width == columns
                    && theme == generation
                    && old_stale == options.stale
                    && show_mode == options.show_major_mode_name
            })
            && self.path == path
            && self.minor == options.minor
            && self.details == options.details;
        if !current {
            self.revision = self.revision.wrapping_add(1);
            self.text.clear();
            write_modeline(&mut self.text, path, mode, columns, options);
            self.path.clear();
            self.path.push_str(path);
            self.minor.clear();
            self.minor.push_str(options.minor);
            self.details.clear();
            self.details.push_str(options.details);
            self.key = Some((
                mode,
                columns,
                generation,
                options.stale,
                options.show_major_mode_name,
            ));
        }
        &self.text
    }
}

pub(super) fn modeline_filename_hit(
    buffer: &(impl ModelineData + ?Sized),
    columns: usize,
    row: usize,
    column: usize,
    modeline_row: usize,
) -> bool {
    row == modeline_row
        && column
            < visible_width(
                &modeline_parts_with_status(
                    buffer.modeline_path(),
                    buffer.modeline_mode(),
                    modeline_detail_allocation(columns, buffer.modeline_details()).1,
                    buffer.modeline_stale(),
                )
                .0,
            )
}

#[cfg(test)]
mod tests {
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
            let row = ov_text::strip_ansi(cache.text_with_options(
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
            let plain = ov_text::strip_ansi(cache.text_with_details(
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
            let plain = ov_text::strip_ansi(cache.text_with_options(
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
            let ordinary = ov_text::strip_ansi(cache.text_with_options(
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
            let plain = ov_text::strip_ansi(cache.text("notes.org", mode, 100, false, ""));
            assert!(plain.contains(mode.label), "{plain}");
        }
        for width in (0..=16).chain([54, 100]) {
            let plain = ov_text::strip_ansi(cache.text_with_options(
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
                ov_text::strip_ansi(&label).starts_with(glyph),
                columns >= threshold
            );
        }
        let mut first = None;
        for columns in 0..30 {
            let mut output = String::new();
            write_modeline_default(&mut output, "界.org", mode, columns);
            let text = ov_text::strip_ansi(&output);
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
                let plain = ov_text::strip_ansi(&output);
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
                assert!(!ov_text::strip_ansi(cache.text(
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
        let wide = ov_text::strip_ansi(cache.text("notes.org", mode, 100, false, "Survey 3/10"));
        assert!(wide.ends_with("(Org Survey 3/10) "), "{wide}");
        let narrow = ov_text::strip_ansi(cache.text("notes.org", mode, 24, false, "Survey 3/10"));
        assert!(narrow.ends_with("(Org) "), "{narrow}");
        let plain = ov_text::strip_ansi(cache.text("notes.org", mode, 100, false, ""));
        assert!(plain.ends_with("(Org) "), "{plain}");
    }
}
