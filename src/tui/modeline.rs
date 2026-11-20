//! Shared modeline formatting and the cache retained by each view.

use super::label::{label_width, shorten_label};
use super::window::{IconLabelRequest, ResponsivePolicy};
use crate::document::OrgCapabilities as _;
use crate::faces;
use crate::glyph_width::visible_width;
use crate::mode::ModeCapabilities as _;
use crate::paths::display_path;
use pere_core::mode::MajorMode;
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
    pere_text::sanitize_label_owned(label)
}

/// The spelling a view's modeline path segments name: the window's own for an
/// ordinary disk file (window plan, =decision-resource-alias-identity=), the
/// resource's backing path for mounted, provider and generated resources.
/// Callers that need an absolute path filter it; the cached modeline does
/// so only when it lays the text out again.
pub(super) fn spelling<'a>(
    view: &'a Path,
    resource: &'a crate::resource::ResourceData,
) -> Option<&'a Path> {
    if resource.identity.is_some() && resource.origin.is_none() {
        Some(view)
    } else {
        resource.backing_path.as_deref()
    }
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
    let prefix = id_parent.map_or_default(|id| format!("{id}/"));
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
        || basename[..4].parse::<i32>().ok()? != i32::from(super::local_time::now().year())
    {
        return None;
    }
    Some(format!("..{}", &basename[5..]))
}

pub(super) trait ModelineData {
    fn modeline_path(&self) -> &str;
    fn modeline_resource_path(&self) -> Option<&Path> {
        None
    }
    fn modeline_revision(&self) -> Option<&str> {
        None
    }
    fn modeline_cache(&mut self) -> Option<&mut ModelineCache> {
        None
    }
    /// The buffer's major mode.
    fn modeline_mode(&self) -> &'static MajorMode;
    fn modeline_icon(&self) -> pere_core::mode::Icon {
        self.modeline_mode().icon()
    }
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
    pub(super) icon: Option<pere_core::mode::Icon>,
    pub(super) stale: bool,
    pub(super) minor: &'a str,
    pub(super) details: &'a str,
    pub(super) show_major_mode_name: bool,
    /// The session's selection count, written in place of empty `details`
    /// when not zero.
    pub(super) selections: usize,
    pub(super) resource_path: Option<&'a Path>,
    pub(super) resource: Option<&'a std::sync::Arc<crate::resource::ResourceData>>,
}

impl Default for ModelineOptions<'_> {
    fn default() -> Self {
        Self {
            icon: None,
            stale: false,
            minor: "",
            details: "",
            show_major_mode_name: true,
            selections: 0,
            resource_path: None,
            resource: None,
        }
    }
}

#[cfg(test)]
fn modeline_parts_with_status(
    path: &str,
    mode: &'static MajorMode,
    columns: usize,
    stale: bool,
) -> (String, usize) {
    modeline_parts_for(
        path,
        (mode, mode.icon()),
        columns,
        stale,
        (None, None),
        None,
        &mut Vec::new(),
    )
}

fn modeline_parts_for(
    path: &str,
    (mode, icon): (&'static MajorMode, pere_core::mode::Icon),
    columns: usize,
    stale: bool,
    resource: (Option<&Path>, Option<&str>),
    hover: Option<usize>,
    targets: &mut Vec<super::segment_targets::PathTarget>,
) -> (String, usize) {
    let pere_core::mode::Icon {
        glyph,
        face: icon_face,
        ..
    } = icon;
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
    let (resource, revision) = resource;
    let full = resource.map(crate::paths::display_home_path);
    let suffix = revision.map(|revision| format!("@{}", pere_text::sanitize_label(revision)));
    let decorated = full.as_ref().map(|full| match &suffix {
        Some(suffix) => format!("{full}{suffix}"),
        None => full.clone(),
    });
    let chosen = decorated
        .as_deref()
        .filter(|full| columns > 54 && label_width(full) <= presentation.label_cells)
        .unwrap_or(path);
    let label = modeline_file_label(chosen, presentation.label_cells, mode.document().is_some());
    let start = if show_glyph {
        visible_width(glyph) + 1
    } else {
        0
    };
    let target_label = match &suffix {
        Some(suffix) => label.strip_suffix(suffix).or_else(|| {
            // A shortened revision can leave part or all of the filename
            // visible. Authorize only the prefix proved by the actual name.
            let name = resource?.file_name()?.to_string_lossy();
            let name = pere_text::sanitize_label(&name);
            let start = label.rfind('/').map_or_default(|index| index + 1);
            let displayed = &label[start..];
            let visible = if displayed.starts_with(name.as_ref()) {
                name.len()
            } else {
                let prefix = displayed.trim_suffix('…');
                name.starts_with(prefix).then_some(prefix.len())?
            };
            (visible > 0).then_some(&label[..start + visible])
        }),
        None => Some(label.as_str()),
    };
    if let (Some(resource), Some(full), Some(target_label)) =
        (resource, full.as_deref(), target_label)
    {
        super::segment_targets::path_layout(target_label, full, resource, start, false, targets);
    } else {
        targets.clear();
    }
    let styled_label = if let Some((directory, basename)) = label.rsplit_once('/') {
        format!(
            "{}{directory}/{}{basename}",
            faces::MODELINE_DIRECTORY.ansi,
            faces::MODELINE_FILENAME.ansi
        )
    } else {
        format!("{}{label}", faces::MODELINE_FILENAME.ansi)
    };
    let styled_label = if let Some(target) = hover
        .and_then(|index| targets.get(index))
        .filter(|target| target.is_directory)
    {
        let mut result = String::new();
        // Rebuild from plain text, placing the bold span inside the directory face.
        let (directory, basename) = label.rsplit_once('/').unwrap_or(("", label.as_str()));
        result.push_str(faces::MODELINE_DIRECTORY.ansi);
        super::segment_targets::append_bold_segment(
            &mut result,
            &label[..directory.len() + 1],
            start,
            target,
        );
        result.push_str(faces::MODELINE_FILENAME.ansi);
        result.push_str(basename);
        result
    } else {
        styled_label
    };
    let label = if show_glyph {
        format!("{}{glyph} \x1b[22m{styled_label}", icon_face.ansi)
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
    write_modeline(
        &mut output,
        buffer.modeline_path(),
        buffer.modeline_mode(),
        columns,
        ModelineOptions {
            icon: Some(buffer.modeline_icon()),
            stale: buffer.modeline_stale(),
            resource_path: buffer.modeline_resource_path(),
            ..ModelineOptions::default()
        },
        buffer.modeline_revision(),
        None,
        &mut Vec::new(),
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
        None,
        None,
        &mut Vec::new(),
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

#[allow(clippy::too_many_arguments)] // One formatter owns the path, revision and paint state.
fn write_modeline(
    output: &mut String,
    path: &str,
    mode: &'static MajorMode,
    columns: usize,
    options: ModelineOptions<'_>,
    revision: Option<&str>,
    hover: Option<usize>,
    targets: &mut Vec<super::segment_targets::PathTarget>,
) {
    let selected;
    let details = if options.details.is_empty() && options.selections > 0 {
        selected = format!("{} selected", options.selections);
        selected.as_str()
    } else {
        options.details
    };
    let (details, columns) = modeline_detail_allocation(columns, details);
    let detail_space = if details.is_empty() { "" } else { " " };
    let (path, padding) = modeline_parts_for(
        path,
        (mode, options.icon.unwrap_or_else(|| mode.icon())),
        columns,
        options.stale,
        (options.resource_path, revision),
        hover,
        targets,
    );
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
    /// The selection count `text` was written with.
    selections: usize,
    /// The minor-mode lighters `text` was written with.
    minor: String,
    details: String,
    icon: Option<(&'static str, crate::faces::FaceId)>,
    key: Option<(&'static MajorMode, usize, u64, bool, bool)>,
    text: String,
    resource_path: Option<std::path::PathBuf>,
    /// The spelling the caller supplied for `resource`'s path segments.
    spelling: Option<std::path::PathBuf>,
    resource: Option<std::sync::Arc<crate::resource::ResourceData>>,
    laid_out_hover: Option<usize>,
    segments: super::segment_targets::PathTargets,
}

impl ModelineCache {
    pub(super) fn target(&self, column: usize) -> Option<&super::segment_targets::PathTarget> {
        self.segments.target(column)
    }
    pub(super) fn hover_at(&mut self, column: Option<usize>) -> bool {
        self.segments.hover_at(column)
    }
    pub(super) fn hovering(&self) -> bool {
        self.segments.hover.is_some()
    }
    pub(super) fn paint_identity(&self) -> (super::cell_map::PaintOwner, u64) {
        (self.paint_owner.clone(), self.revision())
    }

    pub(super) fn revision(&self) -> u64 {
        self.revision
    }
    /// The modeline of the buffer at `path` in `mode`, `columns` wide.
    #[cfg(test)]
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
    #[cfg(test)]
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
        let icon = options.icon.map(|icon| (icon.glyph, icon.face.id()));
        // The window's spelling names the path segments, so a new spelling of
        // the same resource lays the text out again.
        let same_resource = match (&self.resource, options.resource) {
            (Some(old), Some(new)) => {
                std::sync::Arc::ptr_eq(old, new)
                    && self.spelling.as_deref().map(Path::as_os_str)
                        == options.resource_path.map(Path::as_os_str)
            }
            (None, None) => self.resource_path.as_deref() == options.resource_path,
            _ => false,
        };
        let current = self
            .key
            .is_some_and(|(shown, width, theme, old_stale, show_mode)| {
                std::ptr::eq(shown, mode)
                    && width == columns
                    && theme == generation
                    && old_stale == options.stale
                    && show_mode == options.show_major_mode_name
            })
            && self.icon == icon
            && self.path == path
            && self.minor == options.minor
            && self.details == options.details
            && self.selections == options.selections
            && same_resource
            && self.laid_out_hover == self.segments.hover;
        if !current {
            // A changed layout invalidates the old segment identity.
            if self.path != path
                || self.icon != icon
                || !same_resource
                || self.key.is_some_and(|(_, width, _, _, _)| width != columns)
            {
                self.segments.hover = None;
            }
            self.revision = self.revision.wrapping_add(1);
            self.text.clear();
            let original_path = options.resource_path;
            // The window's spelling, when the view supplies one, names the
            // path segments before the resource's backing path.
            let resource_path = options
                .resource_path
                .or_else(|| {
                    options
                        .resource
                        .and_then(|resource| resource.backing_path.as_deref())
                })
                .filter(|path| path.is_absolute());
            let options = ModelineOptions {
                resource_path,
                ..options
            };
            write_modeline(
                &mut self.text,
                path,
                mode,
                columns,
                options,
                options
                    .resource
                    .and_then(|resource| resource.revision.as_deref()),
                self.segments.hover,
                &mut self.segments.targets,
            );
            self.resource_path = if options.resource.is_some() {
                options.resource_path
            } else {
                original_path
            }
            .map(Path::to_owned);
            self.resource = options.resource.cloned();
            self.spelling = original_path.map(Path::to_owned);
            self.laid_out_hover = self.segments.hover;
            self.path.clear();
            self.path.push_str(path);
            self.minor.clear();
            self.minor.push_str(options.minor);
            self.details.clear();
            self.details.push_str(options.details);
            self.selections = options.selections;
            self.icon = icon;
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
    if row != modeline_row {
        return false;
    }
    column
        < visible_width(
            &modeline_parts_for(
                buffer.modeline_path(),
                (buffer.modeline_mode(), buffer.modeline_icon()),
                modeline_detail_allocation(columns, buffer.modeline_details()).1,
                buffer.modeline_stale(),
                (buffer.modeline_resource_path(), buffer.modeline_revision()),
                None,
                &mut Vec::new(),
            )
            .0,
        )
}

#[cfg(test)]
mod tests;
