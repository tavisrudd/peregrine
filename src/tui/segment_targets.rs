//! Segment identity and pointer state shared by window chrome.

use crate::glyph_width::visible_width;

/// Find the target whose displayed cells contain the pointer.
pub(super) fn hit<T: Copy>(
    column: usize,
    targets: impl IntoIterator<Item = (usize, usize, T)>,
) -> Option<T> {
    targets
        .into_iter()
        .find_map(|(start, end, target)| (start..end).contains(&column).then_some(target))
}

/// Admit a target only inside the extent reported by the painter.
pub(super) fn hit_painted<T: Copy>(
    column: usize,
    painted_end: usize,
    targets: impl IntoIterator<Item = (usize, usize, T)>,
) -> Option<T> {
    (column < painted_end)
        .then(|| hit(column, targets))
        .flatten()
}

/// Change target only when its identity changes.
pub(super) fn update<T: PartialEq>(current: &mut T, next: T) -> bool {
    if *current == next {
        return false;
    }
    *current = next;
    true
}

/// One painted segment and its exact filesystem destination.
#[derive(Clone, Debug)]
pub(super) struct PathTarget {
    pub start: usize,
    pub end: usize,
    pub directory: std::path::PathBuf,
    pub is_directory: bool,
}

/// Retained segment geometry and hover shared by chrome surfaces.
#[derive(Default)]
pub(super) struct PathTargets {
    pub targets: Vec<PathTarget>,
    pub hover: Option<usize>,
}
impl PathTargets {
    pub fn target(&self, column: usize) -> Option<&PathTarget> {
        hit(
            column,
            self.targets
                .iter()
                .enumerate()
                .map(|(i, t)| (t.start, t.end, i)),
        )
        .and_then(|i| self.targets.get(i))
    }
    pub fn hover_at(&mut self, column: Option<usize>) -> bool {
        let next = column.and_then(|column| {
            hit(
                column,
                self.targets
                    .iter()
                    .enumerate()
                    .filter(|(_, t)| t.is_directory)
                    .map(|(i, t)| (t.start, t.end, i)),
            )
        });
        update(&mut self.hover, next)
    }
}

/// Append text with the hovered path segment in bold, using displayed cells.
pub(super) fn append_bold_segment(out: &mut String, text: &str, start: usize, target: &PathTarget) {
    let mut cell = start;
    for ch in text.chars() {
        if cell == target.start {
            out.push_str("\x1b[1m");
        }
        if cell == target.end {
            out.push_str("\x1b[22m");
        }
        out.push(ch);
        cell += unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
    }
    if cell == target.end {
        out.push_str("\x1b[22m");
    }
}

/// Start the existing directory controller at a proved segment destination.
pub(super) fn open(
    navigation: &mut super::Navigation,
    directory: std::path::PathBuf,
    size: super::ScreenSize,
) -> Option<super::entry_view::Opening> {
    let launcher = navigation.registry.modes.launcher();
    super::entry_view::Opening::start_project_at(navigation, launcher, Some(directory), size)
}

/// Derive targets from the same chosen label that is painted. Only a label
/// proved to be a suffix of the full display path supplies directory targets.
pub(super) fn path_layout(
    label: &str,
    full: &str,
    path: &std::path::Path,
    start: usize,
    end_is_directory: bool,
    out: &mut Vec<PathTarget>,
) {
    out.clear();
    let Some(parent) = path.parent() else { return };
    let base_start = label.rfind('/').map_or_default(|index| index + 1);
    if full == label
        || full
            .strip_suffix(label)
            .is_some_and(|prefix| prefix.ends_with('/'))
    {
        let directory = &label[..base_start];
        let mut offset = 0;
        for segment in directory.split_inclusive('/') {
            let text = segment.trim_end_matches('/');
            let end = offset + text.len();
            if !text.is_empty() {
                let remaining = directory[end..]
                    .bytes()
                    .filter(|&byte| byte == b'/')
                    .count()
                    .saturating_sub(1);
                if let Some(target) = parent.ancestors().nth(remaining) {
                    let begin_cell = start + visible_width(&label[..offset]);
                    let end_cell = start + visible_width(&label[..end]);
                    out.push(PathTarget {
                        start: begin_cell,
                        end: end_cell,
                        directory: target.to_owned(),
                        is_directory: true,
                    });
                }
            }
            offset += segment.len();
        }
    }
    let begin = start + visible_width(&label[..base_start]);
    let end = start + visible_width(label);
    if begin < end {
        out.push(PathTarget {
            start: begin,
            end,
            directory: if end_is_directory { path } else { parent }.to_owned(),
            is_directory: end_is_directory,
        });
    }
}

#[cfg(test)]
mod tests;
