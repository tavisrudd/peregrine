//! Width-aware presentation of already fetched file facts. No filesystem or subprocess work.

use super::{model::GitEntry, FileInfo};
use crate::tui::{
    canvas::{Canvas, Patch},
    faces::{self, FaceId},
    visible_width,
};
use std::io;
use unicode_width::UnicodeWidthChar;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub(super) enum InfoSkin {
    Neutral,
    Warm,
}

/// The panel's cells for one size and skin, drawn once per change of facts,
/// size or skin; every frame copies them.
pub(in crate::tui) struct InfoRenderCache {
    canvas: Canvas,
    skin: InfoSkin,
    /// The theme generation the cells were drawn with.
    theme: u64,
}

impl InfoSkin {
    pub(super) fn next(self) -> Self {
        match self {
            Self::Neutral => Self::Warm,
            Self::Warm => Self::Neutral,
        }
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Neutral => "Neutral",
            Self::Warm => "Warm",
        }
    }

    fn header_bg(self) -> Option<[u8; 3]> {
        self.face(faces::FILE_INFO_HEADER, faces::FILE_INFO_WARM_HEADER)
            .bg
    }

    fn title(self) -> FaceId {
        self.face(faces::FILE_INFO_TITLE, faces::FILE_INFO_WARM_TITLE)
    }

    fn section(self) -> FaceId {
        self.face(faces::FILE_INFO_SECTION, faces::FILE_INFO_WARM_SECTION)
    }

    fn sha(self) -> FaceId {
        self.face(faces::FILE_INFO_SHA, faces::FILE_INFO_WARM_SHA)
    }

    /// The modeline band: the shared modeline face, or a warm band.
    fn modeline(self) -> Patch {
        Patch::face(&self.face(faces::MODELINE_BAR, faces::FILE_INFO_WARM_MODE_LINE))
    }

    /// This skin's face of the two.
    fn face(self, neutral: FaceId, warm: FaceId) -> FaceId {
        match self {
            Self::Neutral => neutral,
            Self::Warm => warm,
        }
    }
}

impl crate::tui::buffer::AcceptedImage for FileInfo {
    fn accepted_image(&self, facts: crate::tui::buffer::AcceptedImageFacts) -> Option<bool> {
        Some(
            facts.canvas_accepted
                && facts.serial.is_some()
                && self.cached_canvas_current(facts.surface.width, facts.surface.height),
        )
    }
}

impl FileInfo {
    pub(in crate::tui) fn cached_canvas_current(&self, width: usize, height: usize) -> bool {
        !self.render_dirty
            && self.render_cache.as_ref().is_some_and(|cache| {
                cache.canvas.width() == width
                    && cache.canvas.height() == height
                    && cache.skin == self.skin
                    && cache.theme == faces::generation()
            })
    }

    /// The panel's cells at `width` by `height`, drawn again only when the
    /// facts, the size or the skin changed.
    pub(in crate::tui) fn cached_canvas(
        &mut self,
        width: usize,
        height: usize,
    ) -> io::Result<&Canvas> {
        u16::try_from(width).map_err(|_| io::Error::other("terminal width is too large"))?;
        u16::try_from(height).map_err(|_| io::Error::other("terminal height is too large"))?;
        let stale = !self.cached_canvas_current(width, height);
        if stale {
            let mut cache = self.render_cache.take().unwrap_or_else(|| {
                Box::new(InfoRenderCache {
                    canvas: Canvas::default(),
                    skin: self.skin,
                    theme: faces::generation(),
                })
            });
            cache.canvas.begin_frame(width, height);
            self.render(&mut cache.canvas);
            cache.skin = self.skin;
            cache.theme = faces::generation();
            self.render_dirty = false;
            self.render_cache = Some(cache);
        }
        Ok(&self.render_cache.as_ref().unwrap().canvas)
    }

    fn render(&self, canvas: &mut Canvas) {
        let (width, height) = (canvas.width(), canvas.height());
        if height == 0 {
            return;
        }
        let allocation = crate::tui::window::ResponsivePolicy::file_info_space(width, height);
        let content_width = allocation.content_cells;
        let title = canvas.style_of(&self.skin.title());
        let column = canvas.text_styled(0, 0, "File info", content_width, title);
        let column = canvas.text(0, column, "  ", content_width.saturating_sub(column));
        canvas.text(0, column, &self.path, content_width.saturating_sub(column));
        // The header band spans every column, the last one included.
        if let Some(background) = self.skin.header_bg() {
            canvas.fill_background(0, 0, width, background);
        }
        let modeline_row = allocation.modeline_row;
        if let Some(facts) = &self.facts {
            let mut lines = Vec::new();
            lines.extend(wrapped_field("Path", &facts.path, content_width));
            lines.push(format!(
                "{:<LABEL_WIDTH$}{}",
                "Permissions", facts.permissions
            ));
            lines.push(format!("{:<LABEL_WIDTH$}{}", "Modified", facts.modified));
            if let Some(id) = &facts.id {
                lines.extend(wrapped_field("Org ID", id, content_width));
            }
            // Wrapped field rows retain priority over the log section.
            let decisions = crate::tui::window::ResponsivePolicy::file_info_rows(
                allocation,
                lines.len(),
                facts.git.len(),
            );
            let log_count = decisions.log_count;
            let log_start = decisions.log_start;
            let field_rows = decisions.field_rows;
            for (row, line) in lines.iter().enumerate().take(field_rows) {
                canvas.text(row + 1, 0, line, content_width);
            }
            // Outside a repository there are no commits and no header.
            if decisions.show_section {
                let section = canvas.style_of(&self.skin.section());
                canvas.text_styled(log_start, 0, "Recent Git commits", width, section);
            }
            for (row, entry) in facts.git.iter().take(log_count).enumerate() {
                git_line(canvas, log_start + row + 1, entry, content_width, self.skin);
            }
        } else {
            let status = self.error.as_deref().unwrap_or("Loading file information…");
            canvas.text(2, 0, status, content_width);
        }
        if allocation.has_modeline {
            let path = canvas.style_of(&faces::FILE_INFO_PATH);
            canvas.text_styled(modeline_row, 0, &self.path, content_width, path);
            canvas.patch(modeline_row, 0, content_width, self.skin.modeline());
        }
    }
}

/// Field values start after the longest label ("Permissions") and two spaces.
const LABEL_WIDTH: usize = 13;

fn wrapped_field(name: &str, value: &str, width: usize) -> Vec<String> {
    let prefix = format!("{name:<LABEL_WIDTH$}");
    let mut result = Vec::new();
    let mut line = prefix.clone();
    let mut used = visible_width(&line);
    for ch in value.chars() {
        let cells = ch.width().unwrap_or(0);
        if used + cells > width && used > 0 {
            result.push(line);
            line = " ".repeat(prefix.len());
            used = prefix.len();
        }
        line.push(ch);
        used += cells;
    }
    result.push(line);
    result
}

/// Draw one commit on `row`: its short hash, its date when there is room,
/// and as much of its subject as fits in `width` columns.
fn git_line(canvas: &mut Canvas, row: usize, entry: &GitEntry, width: usize, skin: InfoSkin) {
    let sha = canvas.style_of(&skin.sha());
    let mut column = canvas.text_styled(row, 0, &entry.sha, width, sha);
    if crate::tui::window::ResponsivePolicy::file_info_date(width) {
        column = canvas.text(row, column, "  ", width.saturating_sub(column));
        column = canvas.text(row, column, &entry.date, width.saturating_sub(column));
    }
    column = canvas.text(row, column, "  ", width.saturating_sub(column));
    canvas.text(row, column, &entry.subject, width.saturating_sub(column));
}

#[cfg(test)]
mod tests;
