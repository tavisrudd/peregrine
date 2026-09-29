//! Width-aware presentation of already fetched file facts. No filesystem or subprocess work.

use super::{model::GitEntry, FileInfo};
use crate::tui::{
    canvas::{Canvas, Patch, Style},
    faces, visible_width,
};
use ov_render::Face;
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

    fn header_bg(self) -> [u8; 3] {
        match self {
            Self::Neutral => [30, 30, 30],
            Self::Warm => [42, 35, 31],
        }
    }

    fn title_fg(self) -> [u8; 3] {
        match self {
            Self::Neutral => [210, 180, 140],
            Self::Warm => [222, 178, 123],
        }
    }

    fn section_fg(self) -> [u8; 3] {
        match self {
            Self::Neutral => [145, 145, 145],
            Self::Warm => [173, 148, 130],
        }
    }

    fn sha_fg(self) -> [u8; 3] {
        match self {
            Self::Neutral => [130, 175, 130],
            Self::Warm => [178, 167, 112],
        }
    }

    /// The modeline band: the shared modeline face, or a warm band.
    fn modeline(self) -> Patch {
        match self {
            Self::Neutral => Patch::face(&faces::MODELINE_BAR),
            Self::Warm => Patch::background([37, 31, 29]),
        }
    }
}

fn foreground(canvas: &mut Canvas, rgb: [u8; 3], attrs: u16) -> Style {
    Style {
        fg: canvas.palette.rgb(rgb),
        attrs,
        ..Style::PLAIN
    }
}

impl FileInfo {
    /// The panel's cells at `width` by `height`, drawn again only when the
    /// facts, the size or the skin changed.
    pub(in crate::tui) fn cached_canvas(
        &mut self,
        width: usize,
        height: usize,
    ) -> io::Result<&Canvas> {
        u16::try_from(width).map_err(|_| io::Error::other("terminal width is too large"))?;
        u16::try_from(height).map_err(|_| io::Error::other("terminal height is too large"))?;
        let stale = self.render_dirty
            || self.render_cache.as_ref().is_none_or(|cache| {
                cache.canvas.width() != width
                    || cache.canvas.height() != height
                    || cache.skin != self.skin
            });
        if stale {
            let mut cache = self.render_cache.take().unwrap_or_else(|| {
                Box::new(InfoRenderCache {
                    canvas: Canvas::default(),
                    skin: self.skin,
                })
            });
            cache.canvas.begin_frame(width, height);
            self.render(&mut cache.canvas);
            cache.skin = self.skin;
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
        let content_width = width.saturating_sub(1);
        let title = foreground(canvas, self.skin.title_fg(), Face::BOLD);
        let column = canvas.text_styled(0, 0, "File info", content_width, title);
        let column = canvas.text(0, column, "  ", content_width.saturating_sub(column));
        canvas.text(0, column, &self.path, content_width.saturating_sub(column));
        // The header band spans every column, the last one included.
        canvas.fill_background(0, 0, width, self.skin.header_bg());
        let modeline_row = height.saturating_sub(2);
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
            let space = modeline_row.saturating_sub(1);
            let log_count = facts.git.len().min(5).min(space.saturating_sub(1));
            let log_start = modeline_row.saturating_sub(log_count + 1);
            for (row, line) in lines.iter().enumerate().take(log_start.saturating_sub(1)) {
                canvas.text(row + 1, 0, line, content_width);
            }
            // Outside a repository there are no commits and no header.
            if log_count > 0 && log_start > 0 && log_start < modeline_row {
                let section = foreground(canvas, self.skin.section_fg(), 0);
                canvas.text_styled(log_start, 0, "Recent Git commits", width, section);
            }
            for (row, entry) in facts.git.iter().take(log_count).enumerate() {
                git_line(canvas, log_start + row + 1, entry, content_width, self.skin);
            }
        } else {
            let status = self.error.as_deref().unwrap_or("Loading file information…");
            canvas.text(2, 0, status, content_width);
        }
        if height >= 2 {
            let path = foreground(canvas, [153, 155, 159], 0);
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
    let sha = foreground(canvas, skin.sha_fg(), 0);
    let mut column = canvas.text_styled(row, 0, &entry.sha, width, sha);
    if width >= 56 {
        column = canvas.text(row, column, "  ", width.saturating_sub(column));
        column = canvas.text(row, column, &entry.date, width.saturating_sub(column));
    }
    column = canvas.text(row, column, "  ", width.saturating_sub(column));
    canvas.text(row, column, &entry.subject, width.saturating_sub(column));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> FileInfo {
        FileInfo {
            job: None,
            facts: Some(super::super::model::FileFacts {
                path: "~/src/project/notes/a-long-file.org".to_owned(),
                permissions: "0644".to_owned(),
                modified: "2026-09-27 12:34:00 PDT".to_owned(),
                id: Some("org:example-id".to_owned()),
                git: vec![GitEntry {
                    sha: "abc1234".to_owned(),
                    date: "2026-09-26".to_owned(),
                    subject: "Keep complete commit subjects in cached records".to_owned(),
                }],
            }),
            error: None,
            path: "~/src/project/notes/a-long-file.org".to_owned(),
            skin: InfoSkin::Neutral,
            render_cache: None,
            render_dirty: true,
        }
    }

    #[test]
    fn file_info_lines_fit_narrow_and_wide_screens() {
        let entry = GitEntry {
            sha: "abc1234".to_owned(),
            date: "2026-09-27".to_owned(),
            subject: "A long commit subject about the preview renderer".to_owned(),
        };
        let mut canvas = Canvas::new(90, 2);
        git_line(&mut canvas, 0, &entry, 24, InfoSkin::Neutral);
        git_line(&mut canvas, 1, &entry, 80, InfoSkin::Neutral);
        let narrow = canvas.row_text(0);
        let wide = canvas.row_text(1);
        assert!(visible_width(narrow.trim_end()) <= 24);
        assert!(visible_width(wide.trim_end()) <= 80);
        assert!(!narrow.contains(&entry.date));
        assert!(wide.contains(&entry.date));
        assert_eq!(wrapped_field("Path", "a-very-long-name", 18).len(), 4);
    }

    #[test]
    fn cached_facts_reflow_and_reskin_without_refetching() {
        let mut info = fixture();
        let narrow = info.cached_canvas(32, 16).unwrap().text_rows();
        let cached = info.cached_canvas(32, 16).unwrap() as *const Canvas;
        assert_eq!(narrow, info.cached_canvas(32, 16).unwrap().text_rows());
        assert_eq!(cached, info.cached_canvas(32, 16).unwrap() as *const Canvas);
        let canvas = info.cached_canvas(32, 16).unwrap();
        // The header band covers every column; other rows leave the last one.
        assert!(canvas
            .row(0)
            .iter()
            .all(|cell| cell.bg != Face::DEFAULT_COLOR));
        assert!((1..16).all(|row| canvas.row_text(row).ends_with(' ')));
        assert!(canvas.row(14)[0].bg != Face::DEFAULT_COLOR);

        let wide = info.cached_canvas(80, 16).unwrap().ansi();
        let wide_text = info.cached_canvas(80, 16).unwrap().text_rows().join("\n");
        assert!(wide_text.contains("2026-09-26"));
        assert!(wide_text.contains("Keep complete commit subjects"));
        assert_eq!(wide_text.matches("abc1234").count(), 1);
        assert_eq!(info.cycle_skin(), "Warm");
        let warm = info.cached_canvas(80, 16).unwrap().ansi();
        assert_ne!(wide, warm);
    }

    #[test]
    fn fields_align_and_no_commit_header_without_commits() {
        let mut info = fixture();
        let text = info.cached_canvas(80, 16).unwrap().text_rows().join("\n");
        let column = |label: &str| {
            let start = text.find(label).unwrap();
            let rest = &text[start + label.len()..];
            label.len() + rest.len() - rest.trim_start().len()
        };
        assert_eq!(column("Path"), column("Permissions"));
        assert_eq!(column("Modified"), column("Permissions"));
        assert_eq!(column("Org ID"), column("Permissions"));
        assert!(text.contains("Recent Git commits"));
        info.facts.as_mut().unwrap().git.clear();
        info.render_dirty = true;
        let text = info.cached_canvas(80, 16).unwrap().text_rows().join("\n");
        assert!(!text.contains("Recent Git commits"), "{text}");
    }
}
