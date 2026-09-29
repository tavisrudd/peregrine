//! Width-aware presentation of already fetched file facts. No filesystem or subprocess work.

use super::{model::GitEntry, FileInfo};
use crate::tui::{
    ansi_rows::{clip_ansi, paint_background_line},
    faces,
    presenter::frame_move,
    visible_width,
};
use crossterm::{cursor::MoveTo, queue, style::Print};
use std::io::{self, Write};
use unicode_width::UnicodeWidthChar;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub(super) enum InfoSkin {
    Neutral,
    Warm,
}

#[derive(Clone, Copy, Default)]
#[repr(C)]
struct RowSpan {
    start: u32,
    end: u32,
}

const _: () = assert!(std::mem::size_of::<RowSpan>() == 8 && std::mem::align_of::<RowSpan>() == 4);

#[repr(C, align(64))]
pub(in crate::tui) struct InfoRenderCache {
    bytes: Vec<u8>,
    spans: Vec<RowSpan>,
    epoch: u64,
    width: u16,
    height: u16,
    skin: InfoSkin,
}

pub(super) struct RenderWorkspace {
    frame: Vec<u8>,
    ranges: Vec<(usize, usize)>,
}

impl Default for RenderWorkspace {
    fn default() -> Self {
        Self {
            frame: Vec::with_capacity(16 * 1024),
            ranges: Vec::with_capacity(128),
        }
    }
}

const _: () = assert!(
    std::mem::size_of::<InfoRenderCache>() == 64 && std::mem::align_of::<InfoRenderCache>() == 64
);

impl InfoRenderCache {
    pub(in crate::tui) fn row(&self, index: usize) -> &[u8] {
        let span = self.spans[index];
        &self.bytes[span.start as usize..span.end as usize]
    }

    pub(in crate::tui) fn width(&self) -> usize {
        self.width as usize
    }
    pub(in crate::tui) fn height(&self) -> usize {
        self.height as usize
    }

    pub(in crate::tui) fn epoch(&self) -> u64 {
        self.epoch
    }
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

    fn header_bg(self) -> &'static str {
        match self {
            Self::Neutral => "\x1b[48;2;30;30;30m",
            Self::Warm => "\x1b[48;2;42;35;31m",
        }
    }

    fn title_fg(self) -> &'static str {
        match self {
            Self::Neutral => "\x1b[1;38;2;210;180;140m",
            Self::Warm => "\x1b[1;38;2;222;178;123m",
        }
    }

    fn section_fg(self) -> &'static str {
        match self {
            Self::Neutral => "\x1b[38;2;145;145;145m",
            Self::Warm => "\x1b[38;2;173;148;130m",
        }
    }

    fn sha_fg(self) -> &'static str {
        match self {
            Self::Neutral => "\x1b[38;2;130;175;130m",
            Self::Warm => "\x1b[38;2;178;167;112m",
        }
    }

    fn modeline_bg(self) -> &'static str {
        match self {
            Self::Neutral => faces::MODELINE_BAR.ansi,
            Self::Warm => "\x1b[48;2;37;31;29m",
        }
    }
}

impl FileInfo {
    pub(in crate::tui) fn cached_rows(
        &mut self,
        width: usize,
        height: usize,
    ) -> io::Result<&InfoRenderCache> {
        let stale = self.render_dirty
            || self.render_cache.as_ref().is_none_or(|cache| {
                cache.width() != width || cache.height() != height || cache.skin != self.skin
            });
        if stale {
            let width = u16::try_from(width)
                .map_err(|_| io::Error::other("terminal width is too large"))?;
            let height = u16::try_from(height)
                .map_err(|_| io::Error::other("terminal height is too large"))?;
            let mut workspace = std::mem::take(&mut self.render_workspace);
            workspace.frame.clear();
            let rendered =
                self.render_uncached(&mut workspace.frame, width as usize, height as usize);
            if let Err(error) = rendered {
                self.render_workspace = workspace;
                return Err(error);
            }
            let mut cache = self.render_cache.take().unwrap_or(InfoRenderCache {
                bytes: Vec::with_capacity(16 * 1024),
                spans: Vec::with_capacity(128),
                epoch: 0,
                width,
                height,
                skin: self.skin,
            });
            let packed = pack_frame_rows(
                &workspace.frame,
                height as usize,
                &mut workspace.ranges,
                &mut cache.bytes,
                &mut cache.spans,
            );
            self.render_workspace = workspace;
            if let Err(error) = packed {
                self.render_cache = Some(cache);
                return Err(error);
            }
            self.render_epoch = self.render_epoch.wrapping_add(1);
            cache.width = width;
            cache.height = height;
            cache.skin = self.skin;
            cache.epoch = self.render_epoch;
            self.render_dirty = false;
            self.render_cache = Some(cache);
        }
        Ok(self.render_cache.as_ref().unwrap())
    }

    fn render_uncached(
        &self,
        output: &mut impl Write,
        width: usize,
        height: usize,
    ) -> io::Result<()> {
        if height == 0 {
            return Ok(());
        }
        let content_width = width.saturating_sub(1);
        let title = format!("{}File info\x1b[0m  {}", self.skin.title_fg(), self.path);
        // The header band spans every column, the last one included.
        queue!(
            output,
            MoveTo(0, 0),
            Print(paint_background_line(
                &clip_ansi(&title, content_width),
                width,
                self.skin.header_bg()
            ))
        )?;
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
            for (row, line) in lines
                .into_iter()
                .enumerate()
                .take(log_start.saturating_sub(1))
            {
                queue!(
                    output,
                    MoveTo(0, (row + 1) as u16),
                    Print(clip_ansi(&line, content_width))
                )?;
            }
            // Outside a repository there are no commits and no header.
            if log_count > 0 && log_start > 0 && log_start < modeline_row {
                queue!(
                    output,
                    MoveTo(0, log_start as u16),
                    Print(format!(
                        "{}Recent Git commits\x1b[0m",
                        self.skin.section_fg()
                    ))
                )?;
            }
            for (row, entry) in facts.git.iter().take(log_count).enumerate() {
                let line = git_line(entry, content_width, self.skin);
                queue!(output, MoveTo(0, (log_start + row + 1) as u16), Print(line))?;
            }
        } else {
            let status = self.error.as_deref().unwrap_or("Loading file information…");
            queue!(
                output,
                MoveTo(0, 2),
                Print(clip_ansi(status, content_width))
            )?;
        }
        if height >= 2 {
            let bg = self.skin.modeline_bg();
            queue!(
                output,
                MoveTo(0, modeline_row as u16),
                Print(format!(
                    "{bg}\x1b[38;2;153;155;159m{}\x1b[0m{bg}{}\x1b[0m",
                    clip_ansi(&self.path, content_width),
                    " ".repeat(content_width.saturating_sub(visible_width(&self.path)))
                ))
            )?;
        }
        Ok(())
    }
}

fn pack_frame_rows(
    frame: &[u8],
    height: usize,
    ranges: &mut Vec<(usize, usize)>,
    bytes: &mut Vec<u8>,
    spans: &mut Vec<RowSpan>,
) -> io::Result<()> {
    ranges.clear();
    ranges.resize(height, (0, 0));
    bytes.clear();
    spans.clear();
    bytes.reserve(frame.len());
    spans.reserve(height);
    let mut current = None;
    let mut segment = 0;
    let mut index = 0;
    while index < frame.len() {
        if let Some((next, row)) = frame_move(frame, index) {
            if let Some(row) = current {
                ranges[row] = (segment, index);
            }
            current = (row < height).then_some(row);
            segment = next;
            index = next;
        } else {
            index += 1;
        }
    }
    if let Some(row) = current {
        ranges[row] = (segment, frame.len());
    }
    for &(start, end) in ranges.iter() {
        let offset = u32::try_from(bytes.len())
            .map_err(|_| io::Error::other("file info frame exceeds 4 GiB"))?;
        bytes.extend_from_slice(&frame[start..end]);
        let next = u32::try_from(bytes.len())
            .map_err(|_| io::Error::other("file info frame exceeds 4 GiB"))?;
        spans.push(RowSpan {
            start: offset,
            end: next,
        });
    }
    Ok(())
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

fn git_line(entry: &GitEntry, width: usize, skin: InfoSkin) -> String {
    let show_date = width >= 56;
    let date = if show_date {
        format!("  {}", entry.date)
    } else {
        String::new()
    };
    let prefix = format!("{}{}\x1b[0m{}  ", skin.sha_fg(), entry.sha, date);
    let subject_width = width.saturating_sub(visible_width(&prefix));
    clip_ansi(
        &format!("{prefix}{}", clip_ansi(&entry.subject, subject_width)),
        width,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::{strip_ansi, ScreenPresenter};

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
            render_workspace: RenderWorkspace::default(),
            render_dirty: true,
            render_epoch: 0,
        }
    }

    #[test]
    fn file_info_lines_fit_narrow_and_wide_screens() {
        let entry = GitEntry {
            sha: "abc1234".to_owned(),
            date: "2026-09-27".to_owned(),
            subject: "A long commit subject about the preview renderer".to_owned(),
        };
        assert!(visible_width(&git_line(&entry, 24, InfoSkin::Neutral)) <= 24);
        assert!(visible_width(&git_line(&entry, 80, InfoSkin::Neutral)) <= 80);
        assert!(!git_line(&entry, 24, InfoSkin::Neutral).contains(&entry.date));
        assert!(git_line(&entry, 80, InfoSkin::Neutral).contains(&entry.date));
        assert_eq!(wrapped_field("Path", "a-very-long-name", 18).len(), 4);
    }

    #[test]
    fn cached_facts_reflow_and_reskin_without_refetching() {
        let mut info = fixture();
        let narrow = info.cached_rows(32, 16).unwrap().bytes.clone();
        let cached = info.render_cache.as_ref().unwrap().bytes.as_ptr();
        let again = info.cached_rows(32, 16).unwrap().bytes.clone();
        assert_eq!(narrow, again);
        assert_eq!(cached, info.render_cache.as_ref().unwrap().bytes.as_ptr());
        let rows = info.cached_rows(32, 16).unwrap();
        assert_eq!(visible_width(&String::from_utf8_lossy(rows.row(0))), 32);
        assert!((1..16).all(|row| visible_width(&String::from_utf8_lossy(rows.row(row))) <= 31));
        assert!(rows.row(14).starts_with(b"\x1b[48"));

        let wide = info.cached_rows(80, 16).unwrap().bytes.clone();
        assert!(String::from_utf8_lossy(&wide).contains("2026-09-26"));
        assert!(String::from_utf8_lossy(&wide).contains("Keep complete commit subjects"));
        assert_eq!(info.cycle_skin(), "Warm");
        let warm = info.cached_rows(80, 16).unwrap().bytes.clone();
        assert_ne!(wide, warm);
        assert_eq!(
            strip_ansi(&String::from_utf8_lossy(&wide))
                .matches("abc1234")
                .count(),
            1
        );
    }

    #[test]
    fn warm_info_presenter_reuses_all_row_and_output_capacity() {
        let mut info = fixture();
        let cache = info.cached_rows(80, 24).unwrap();
        let mut presenter = ScreenPresenter::default();
        let mut output = Vec::with_capacity(4096);
        presenter
            .present_info(&mut output, cache, Some("Opened file"))
            .unwrap();
        let row_capacities: Vec<_> = presenter.front.iter().map(Vec::capacity).collect();
        let output_capacity = output.capacity();
        let cache_bytes = cache.bytes.as_ptr();
        for _ in 0..1000 {
            output.clear();
            presenter
                .present_info(&mut output, cache, Some("Opened file"))
                .unwrap();
        }
        assert_eq!(output.capacity(), output_capacity);
        assert_eq!(
            presenter
                .front
                .iter()
                .map(Vec::capacity)
                .collect::<Vec<_>>(),
            row_capacities
        );
        assert_eq!(cache.bytes.as_ptr(), cache_bytes);
    }

    #[test]
    #[ignore = "manual perf stat and latency profile"]
    fn profile_warm_info_presenter() {
        let mut info = fixture();
        let cache = info.cached_rows(80, 24).unwrap();
        let mut presenter = ScreenPresenter::default();
        let mut output = Vec::with_capacity(4096);
        presenter
            .present_info(&mut output, cache, Some("Opened file"))
            .unwrap();
        let start = std::time::Instant::now();
        for _ in 0..100_000 {
            output.clear();
            presenter
                .present_info(&mut output, cache, Some("Opened file"))
                .unwrap();
            std::hint::black_box(output.len());
        }
        eprintln!(
            "warm info frame: {:.1} ns",
            start.elapsed().as_nanos() as f64 / 100_000.0
        );
    }

    #[test]
    fn fields_align_and_no_commit_header_without_commits() {
        let mut info = fixture();
        let text = strip_ansi(&String::from_utf8_lossy(
            &info.cached_rows(80, 16).unwrap().bytes,
        ));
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
        let text = strip_ansi(&String::from_utf8_lossy(
            &info.cached_rows(80, 16).unwrap().bytes,
        ));
        assert!(!text.contains("Recent Git commits"), "{text}");
    }
}
