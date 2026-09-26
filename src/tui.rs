//! Read-only outline browser over the same renderer used by fzf previews.

use super::{document_title, render_view, visible_source, HeadingRow, RenderOutput};
use crossterm::{
    cursor::{Hide, MoveTo, Show},
    event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    execute, queue,
    style::Print,
    terminal::{self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen},
};
use std::{
    collections::HashSet,
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
};
use unicode_width::UnicodeWidthChar;

const HELP: &[&str] = &[
    "j / k, arrows       scroll one line",
    "PageUp / PageDown   scroll a page",
    "g / G               start / end",
    "Tab / Shift-Tab     next / previous heading",
    "] / [               next / previous heading",
    "u                   parent heading",
    "Enter / Space       fold or expand current entry",
    "Left / Right        fold / expand current entry",
    "zM / zR             fold top-level entries / expand all",
    "/, Ctrl-S, Ctrl-R  Swiper-style search with matching lines below",
    "Search: arrows, C-n/p, C-s/r select; Enter accepts",
    "Search: Esc/C-g cancels and restores the old cursor",
    "n / N               next / previous accepted search match",
    "?                   toggle help",
    "q, Esc, Ctrl-G      exit",
];

#[derive(Clone)]
struct Search {
    query: String,
    input_cursor: usize,
    origin: usize,
    direction: i8,
    matches: Vec<usize>,
    selected: usize,
}

struct App {
    source: String,
    path: PathBuf,
    title: String,
    folded: HashSet<usize>,
    top_levels: Vec<usize>,
    view: RenderOutput,
    lines: Vec<String>,
    plain_lines: Vec<String>,
    cursor: usize,
    top: usize,
    search: Option<Search>,
    last_query: String,
    help: bool,
    z_prefix: bool,
    width: usize,
    height: usize,
}

impl App {
    fn new(source: &str, path: &Path, width: usize, height: usize) -> Self {
        let folded = HashSet::new();
        let (_, headings, _) = visible_source(source, &folded);
        let top_levels = headings
            .iter()
            .filter(|(_, (level, ..))| *level == 1)
            .map(|(offset, _)| *offset)
            .collect();
        let mut app = Self {
            source: source.to_owned(),
            path: path.to_owned(),
            title: document_title(source, path),
            folded,
            top_levels,
            view: RenderOutput {
                text: String::new(),
                headings: Vec::new(),
            },
            lines: Vec::new(),
            plain_lines: Vec::new(),
            cursor: 0,
            top: 0,
            search: None,
            last_query: String::new(),
            help: false,
            z_prefix: false,
            width,
            height,
        };
        app.reflow(width, height);
        app
    }

    fn viewport_height(&self) -> usize {
        self.height
            .saturating_sub(4 + self.search_rows() + usize::from(self.search.is_some()))
            .max(1)
    }

    fn search_rows(&self) -> usize {
        if self.search.is_some() {
            self.height.saturating_sub(8).min(8)
        } else {
            0
        }
    }

    fn reflow(&mut self, width: usize, height: usize) {
        self.width = width;
        self.height = height;
        self.view = render_view(
            &self.source,
            width.saturating_sub(3).max(20),
            true,
            &self.folded,
        );
        self.lines = self.view.text.lines().map(str::to_owned).collect();
        self.plain_lines = self.lines.iter().map(|line| strip_ansi(line)).collect();
        self.cursor = self.cursor.min(self.lines.len().saturating_sub(1));
        if let Some(query) = self.search.as_ref().map(|search| search.query.clone()) {
            let matches = self.search_candidates(&query);
            let selected = matches
                .iter()
                .position(|row| *row >= self.cursor)
                .unwrap_or(0);
            if let Some(row) = matches.get(selected) {
                self.cursor = *row;
            }
            let search = self.search.as_mut().unwrap();
            search.matches = matches;
            search.selected = selected;
        }
        self.ensure_visible();
    }

    fn ensure_visible(&mut self) {
        let viewport = self.viewport_height();
        if self.cursor < self.top {
            self.top = self.cursor;
        } else if self.cursor >= self.top + viewport {
            self.top = self.cursor + 1 - viewport;
        }
        self.top = self.top.min(self.lines.len().saturating_sub(1));
    }

    fn move_by(&mut self, amount: isize) {
        let last = self.lines.len().saturating_sub(1) as isize;
        self.cursor = (self.cursor as isize + amount).clamp(0, last) as usize;
        self.ensure_visible();
    }

    fn heading_at_cursor(&self) -> Option<&HeadingRow> {
        self.view
            .headings
            .iter()
            .rev()
            .find(|heading| heading.row <= self.cursor)
    }

    fn select_heading(&mut self, offset: usize) {
        if let Some(heading) = self
            .view
            .headings
            .iter()
            .find(|heading| heading.offset == offset)
        {
            self.cursor = heading.row;
            self.ensure_visible();
        }
    }

    fn next_heading(&mut self) {
        if let Some(heading) = self
            .view
            .headings
            .iter()
            .find(|heading| heading.row > self.cursor)
        {
            self.cursor = heading.row;
            self.ensure_visible();
        }
    }

    fn previous_heading(&mut self) {
        if let Some(heading) = self
            .view
            .headings
            .iter()
            .rev()
            .find(|heading| heading.row < self.cursor)
        {
            self.cursor = heading.row;
            self.ensure_visible();
        }
    }

    fn parent_heading(&mut self) {
        let Some(current) = self.heading_at_cursor() else {
            return;
        };
        if let Some(parent) = self
            .view
            .headings
            .iter()
            .rev()
            .find(|heading| heading.row < current.row && heading.level < current.level)
        {
            self.cursor = parent.row;
            self.ensure_visible();
        }
    }

    fn set_fold(&mut self, fold: Option<bool>) {
        let Some(offset) = self.heading_at_cursor().map(|heading| heading.offset) else {
            return;
        };
        let should_fold = fold.unwrap_or(!self.folded.contains(&offset));
        if should_fold {
            self.folded.insert(offset);
        } else {
            self.folded.remove(&offset);
        }
        self.reflow(self.width, self.height);
        self.select_heading(offset);
    }

    fn fold_top_levels(&mut self) {
        let current = self.heading_at_cursor().map(|heading| heading.offset);
        self.folded.extend(self.top_levels.iter().copied());
        self.reflow(self.width, self.height);
        if let Some(offset) = current {
            self.select_heading(offset);
        }
    }

    fn expand_all(&mut self) {
        let current = self.heading_at_cursor().map(|heading| heading.offset);
        self.folded.clear();
        self.reflow(self.width, self.height);
        if let Some(offset) = current {
            self.select_heading(offset);
        }
    }

    fn matches(&self, query: &str) -> Vec<usize> {
        if query.is_empty() {
            return Vec::new();
        }
        self.plain_lines
            .iter()
            .enumerate()
            .filter_map(|(row, line)| match_ranges(line, query).map(|_| row))
            .collect()
    }

    fn search_candidates(&self, query: &str) -> Vec<usize> {
        if query.is_empty() {
            (0..self.lines.len()).collect()
        } else {
            self.matches(query)
        }
    }

    fn jump_match(&mut self, query: &str, start: usize, direction: i8, include_start: bool) {
        let matches = self.matches(query);
        if matches.is_empty() {
            return;
        }
        let target = if direction >= 0 {
            matches
                .iter()
                .copied()
                .find(|row| *row > start || (include_start && *row == start))
                .unwrap_or(matches[0])
        } else {
            matches
                .iter()
                .rev()
                .copied()
                .find(|row| *row < start || (include_start && *row == start))
                .unwrap_or(*matches.last().unwrap())
        };
        self.cursor = target;
        self.ensure_visible();
    }

    fn start_search(&mut self, direction: i8) {
        let origin = self.cursor;
        self.search = Some(Search {
            query: String::new(),
            input_cursor: 0,
            origin,
            direction,
            matches: self.search_candidates(""),
            selected: origin.min(self.lines.len().saturating_sub(1)),
        });
        self.ensure_visible();
    }

    fn edit_search(&mut self, key: KeyEvent) {
        let mut changed = false;
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            match key.code {
                KeyCode::Char('s') => {
                    self.search.as_mut().unwrap().direction = 1;
                    self.move_search_match(1);
                }
                KeyCode::Char('r') => {
                    self.search.as_mut().unwrap().direction = -1;
                    self.move_search_match(-1);
                }
                KeyCode::Char('n') => self.move_search_match(1),
                KeyCode::Char('p') => self.move_search_match(-1),
                KeyCode::Char('a') => self.search.as_mut().unwrap().input_cursor = 0,
                KeyCode::Char('e') => {
                    let search = self.search.as_mut().unwrap();
                    search.input_cursor = search.query.chars().count();
                }
                KeyCode::Char('b') => {
                    let search = self.search.as_mut().unwrap();
                    search.input_cursor = search.input_cursor.saturating_sub(1);
                }
                KeyCode::Char('f') => {
                    let search = self.search.as_mut().unwrap();
                    search.input_cursor =
                        (search.input_cursor + 1).min(search.query.chars().count());
                }
                KeyCode::Char('k') => {
                    let search = self.search.as_mut().unwrap();
                    search
                        .query
                        .truncate(char_to_byte(&search.query, search.input_cursor));
                    changed = true;
                }
                KeyCode::Char('u') => {
                    let search = self.search.as_mut().unwrap();
                    search.query.clear();
                    search.input_cursor = 0;
                    changed = true;
                }
                KeyCode::Char('w') => {
                    let search = self.search.as_mut().unwrap();
                    let prefix: Vec<char> =
                        search.query.chars().take(search.input_cursor).collect();
                    let mut start = prefix.len();
                    while start > 0 && prefix[start - 1].is_whitespace() {
                        start -= 1;
                    }
                    while start > 0 && !prefix[start - 1].is_whitespace() {
                        start -= 1;
                    }
                    let from = char_to_byte(&search.query, start);
                    let to = char_to_byte(&search.query, search.input_cursor);
                    search.query.replace_range(from..to, "");
                    search.input_cursor = start;
                    changed = true;
                }
                _ => {}
            }
        } else {
            match key.code {
                KeyCode::Esc => {
                    self.cancel_search();
                }
                KeyCode::Enter => {
                    if let Some(search) = self.search.take() {
                        if !search.query.is_empty() {
                            self.last_query = search.query;
                        }
                        self.ensure_visible();
                    }
                }
                KeyCode::Down | KeyCode::Tab => self.move_search_match(1),
                KeyCode::Up | KeyCode::BackTab => self.move_search_match(-1),
                KeyCode::PageDown => self.move_search_match(self.search_rows() as isize),
                KeyCode::PageUp => self.move_search_match(-(self.search_rows() as isize)),
                KeyCode::Left | KeyCode::Home => {
                    let search = self.search.as_mut().unwrap();
                    search.input_cursor = if key.code == KeyCode::Home {
                        0
                    } else {
                        search.input_cursor.saturating_sub(1)
                    };
                }
                KeyCode::Right | KeyCode::End => {
                    let search = self.search.as_mut().unwrap();
                    search.input_cursor = if key.code == KeyCode::End {
                        search.query.chars().count()
                    } else {
                        (search.input_cursor + 1).min(search.query.chars().count())
                    };
                }
                KeyCode::Backspace | KeyCode::Delete => {
                    let search = self.search.as_mut().unwrap();
                    let start = if key.code == KeyCode::Backspace {
                        search.input_cursor.saturating_sub(1)
                    } else {
                        search.input_cursor
                    };
                    let end = if key.code == KeyCode::Backspace {
                        search.input_cursor
                    } else {
                        (search.input_cursor + 1).min(search.query.chars().count())
                    };
                    if start < end {
                        let from = char_to_byte(&search.query, start);
                        let to = char_to_byte(&search.query, end);
                        search.query.replace_range(from..to, "");
                        search.input_cursor = start;
                        changed = true;
                    }
                }
                KeyCode::Char(ch) if !key.modifiers.contains(KeyModifiers::ALT) => {
                    let search = self.search.as_mut().unwrap();
                    let at = char_to_byte(&search.query, search.input_cursor);
                    search.query.insert(at, ch);
                    search.input_cursor += 1;
                    changed = true;
                }
                _ => {}
            }
        }
        if changed {
            self.refresh_search();
        }
    }

    fn refresh_search(&mut self) {
        let Some(search) = &self.search else { return };
        let (query, origin, direction) = (search.query.clone(), search.origin, search.direction);
        let matches = self.search_candidates(&query);
        let selected = if direction >= 0 {
            matches.iter().position(|row| *row >= origin).unwrap_or(0)
        } else {
            matches
                .iter()
                .rposition(|row| *row <= origin)
                .unwrap_or(matches.len().saturating_sub(1))
        };
        let search = self.search.as_mut().unwrap();
        search.matches = matches;
        search.selected = selected;
        if let Some(row) = search.matches.get(selected) {
            self.cursor = *row;
            self.ensure_visible();
        }
    }

    fn move_search_match(&mut self, amount: isize) {
        let Some(search) = &mut self.search else {
            return;
        };
        if search.matches.is_empty() {
            return;
        }
        search.selected =
            (search.selected as isize + amount).rem_euclid(search.matches.len() as isize) as usize;
        self.cursor = search.matches[search.selected];
        self.ensure_visible();
    }

    fn cancel_search(&mut self) {
        if let Some(search) = self.search.take() {
            self.cursor = search.origin;
            self.ensure_visible();
        }
    }

    fn active_query(&self) -> &str {
        self.search
            .as_ref()
            .map_or(&self.last_query, |search| &search.query)
    }

    fn status(&self) -> String {
        if let Some(search) = &self.search {
            return format!(
                "{}/{}  · ↑↓/C-n/p select · C-s/r next/previous · Enter accept · Esc/C-g cancel",
                if search.matches.is_empty() {
                    0
                } else {
                    search.selected + 1
                },
                search.matches.len()
            );
        }
        if self.help {
            return "? close help · q/Ctrl-G exit".to_owned();
        }
        format!(
            "{}/{}  {}  · Tab headings · Enter fold · / search · ? help · q/Ctrl-G exit",
            self.cursor.saturating_add(1),
            self.lines.len(),
            self.heading_at_cursor()
                .map_or("", |heading| heading.title.as_str())
        )
    }

    fn key(&mut self, key: KeyEvent) -> bool {
        if key.kind == KeyEventKind::Release {
            return false;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('g') {
            if self.search.is_some() {
                self.cancel_search();
                return false;
            }
            return true;
        }
        if self.search.is_some() {
            self.edit_search(key);
            return false;
        }
        if self.help {
            self.help = false;
            return matches!(key.code, KeyCode::Char('q'));
        }
        if self.z_prefix {
            self.z_prefix = false;
            match key.code {
                KeyCode::Char('M') => self.fold_top_levels(),
                KeyCode::Char('R') => self.expand_all(),
                _ => {}
            }
            return false;
        }
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => return true,
            KeyCode::Char('?') => self.help = true,
            KeyCode::Char('j') | KeyCode::Down => self.move_by(1),
            KeyCode::Char('k') | KeyCode::Up => self.move_by(-1),
            KeyCode::PageDown => self.move_by(self.viewport_height() as isize),
            KeyCode::PageUp => self.move_by(-(self.viewport_height() as isize)),
            KeyCode::Char('g') | KeyCode::Home => {
                self.cursor = 0;
                self.ensure_visible();
            }
            KeyCode::Char('G') | KeyCode::End => {
                self.cursor = self.lines.len().saturating_sub(1);
                self.ensure_visible();
            }
            KeyCode::Tab | KeyCode::Char(']') => self.next_heading(),
            KeyCode::BackTab | KeyCode::Char('[') => self.previous_heading(),
            KeyCode::Char('u') => self.parent_heading(),
            KeyCode::Enter | KeyCode::Char(' ') => self.set_fold(None),
            KeyCode::Left => self.set_fold(Some(true)),
            KeyCode::Right => self.set_fold(Some(false)),
            KeyCode::Char('z') => self.z_prefix = true,
            KeyCode::Char('/') => self.start_search(1),
            KeyCode::Char('n') if !self.last_query.is_empty() => {
                self.jump_match(&self.last_query.clone(), self.cursor, 1, false);
            }
            KeyCode::Char('N') if !self.last_query.is_empty() => {
                self.jump_match(&self.last_query.clone(), self.cursor, -1, false);
            }
            KeyCode::Char('s') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.start_search(1)
            }
            KeyCode::Char('r') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.start_search(-1)
            }
            _ => {}
        }
        false
    }

    fn draw(&mut self, output: &mut impl Write) -> io::Result<()> {
        let (cols, rows) = terminal::size()?;
        if cols as usize != self.width || rows as usize != self.height {
            self.reflow(cols as usize, rows as usize);
        }
        if rows < 5 || cols < 12 {
            queue!(
                output,
                Clear(ClearType::All),
                MoveTo(0, 0),
                Print("Terminal too small")
            )?;
            return output.flush();
        }
        queue!(output, Clear(ClearType::All), Hide)?;
        let title = format!("\x1b[1;38;2;197;123;219m{}\x1b[0m", self.title);
        let path = format!("\x1b[2m{}\x1b[0m", self.path.display());
        queue!(
            output,
            MoveTo(0, 0),
            Print(clip_ansi(&title, cols as usize))
        )?;
        queue!(output, MoveTo(0, 1), Print(clip_ansi(&path, cols as usize)))?;
        queue!(output, MoveTo(0, 2), Print("─".repeat(cols as usize)))?;
        let viewport = self.viewport_height();
        let query = self.active_query().to_owned();
        let matches: HashSet<usize> = if query.is_empty() {
            HashSet::new()
        } else if let Some(search) = &self.search {
            search.matches.iter().copied().collect()
        } else {
            self.matches(&query).into_iter().collect()
        };
        if self.help {
            for (screen_row, entry) in HELP.iter().take(viewport).enumerate() {
                queue!(
                    output,
                    MoveTo(0, (screen_row + 3) as u16),
                    Print(clip_ansi(entry, cols as usize))
                )?;
            }
        } else {
            for screen_row in 0..viewport {
                let row = self.top + screen_row;
                if row >= self.lines.len() {
                    break;
                }
                let marker = if row == self.cursor {
                    "\x1b[1;38;2;81;175;239m▶\x1b[0m "
                } else if matches.contains(&row) {
                    "\x1b[38;2;252;206;123m·\x1b[0m "
                } else {
                    "  "
                };
                let content = if matches.contains(&row) {
                    highlight_matches(
                        &self.lines[row],
                        &query,
                        self.search.is_some() && row == self.cursor,
                    )
                } else {
                    self.lines[row].clone()
                };
                queue!(
                    output,
                    MoveTo(0, (screen_row + 3) as u16),
                    Print(marker),
                    Print(clip_ansi(&content, cols.saturating_sub(2) as usize))
                )?;
            }
        }
        if let Some(search) = &self.search {
            let prompt = format!(
                "\x1b[1;38;2;81;175;239mSwiper {}:\x1b[0m {}",
                if search.direction >= 0 { "→" } else { "←" },
                search_prompt(&search.query, search.input_cursor)
            );
            queue!(
                output,
                MoveTo(0, (3 + viewport) as u16),
                Print(clip_ansi(&prompt, cols as usize))
            )?;
            let rows = self.search_rows();
            let first = search
                .selected
                .saturating_sub(rows / 2)
                .min(search.matches.len().saturating_sub(rows));
            let number_width = self.lines.len().max(1).to_string().len();
            for (screen_row, index) in (first..search.matches.len()).take(rows).enumerate() {
                let row = search.matches[index];
                let current = index == search.selected;
                let label = format!("{:>number_width$} ", row + 1);
                let base = if current {
                    "\x1b[48;2;42;46;56m\x1b[38;2;255;255;255m"
                } else {
                    "\x1b[38;2;255;255;255m"
                };
                let line = format!("{base}{}\x1b[0m", self.plain_lines[row]);
                let colored = format!(
                    "{base}{label}{}",
                    highlight_matches(&line, &search.query, current)
                );
                queue!(
                    output,
                    MoveTo(0, (4 + viewport + screen_row) as u16),
                    Print(clip_ansi(&colored, cols as usize))
                )?;
            }
        }
        let status = format!("\x1b[7m{}\x1b[0m", self.status());
        queue!(
            output,
            MoveTo(0, rows - 1),
            Print(clip_ansi(&status, cols as usize))
        )?;
        output.flush()
    }
}

fn strip_ansi(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for code in chars.by_ref() {
                if code == 'm' {
                    break;
                }
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn char_to_byte(text: &str, index: usize) -> usize {
    text.char_indices()
        .nth(index)
        .map_or(text.len(), |(byte, _)| byte)
}

fn search_prompt(query: &str, cursor: usize) -> String {
    let start = char_to_byte(query, cursor);
    let end = char_to_byte(query, cursor + 1);
    let current = if start == end {
        " "
    } else {
        &query[start..end]
    };
    format!(
        "{}\x1b[48;2;220;50;47m{}\x1b[0m{}",
        &query[..start],
        current,
        &query[end..]
    )
}

fn match_ranges(line: &str, query: &str) -> Option<Vec<(usize, usize)>> {
    let mut folded = Vec::new();
    let mut source_positions = Vec::new();
    for (index, ch) in line.chars().enumerate() {
        for lower in ch.to_lowercase() {
            folded.push(lower);
            source_positions.push(index);
        }
    }
    let mut ranges = Vec::new();
    let mut offset = 0;
    for token in query.split_whitespace() {
        let needle: Vec<char> = token.chars().flat_map(char::to_lowercase).collect();
        let found = folded[offset..]
            .windows(needle.len())
            .position(|window| window == needle)?;
        let start = offset + found;
        let end = start + needle.len();
        ranges.push((source_positions[start], source_positions[end - 1] + 1));
        offset = end;
    }
    Some(ranges)
}

fn clip_ansi(text: &str, max_width: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' && chars.peek() == Some(&'[') {
            out.push(ch);
            out.push(chars.next().unwrap());
            for code in chars.by_ref() {
                out.push(code);
                if code == 'm' {
                    break;
                }
            }
            continue;
        }
        let width = ch.width().unwrap_or(0);
        if used + width > max_width {
            break;
        }
        out.push(ch);
        used += width;
    }
    out.push_str("\x1b[0m");
    out
}

fn highlight_matches(text: &str, query: &str, selected: bool) -> String {
    if query.is_empty() {
        return text.to_owned();
    }
    let plain = strip_ansi(text);
    let Some(mut ranges) = match_ranges(&plain, query) else {
        return text.to_owned();
    };
    let mut folded = Vec::new();
    let mut positions = Vec::new();
    for (index, ch) in plain.chars().enumerate() {
        for lower in ch.to_lowercase() {
            folded.push(lower);
            positions.push(index);
        }
    }
    for token in query.split_whitespace() {
        let needle: Vec<char> = token.chars().flat_map(char::to_lowercase).collect();
        for (index, window) in folded.windows(needle.len()).enumerate() {
            if window == needle {
                ranges.push((positions[index], positions[index + needle.len() - 1] + 1));
            }
        }
    }
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (start, end) in ranges {
        if let Some(last) = merged.last_mut() {
            if start <= last.1 {
                last.1 = last.1.max(end);
                continue;
            }
        }
        merged.push((start, end));
    }
    let ranges = merged;
    let overlay = if selected {
        "\x1b[48;2;139;0;0m\x1b[38;2;255;255;255m"
    } else {
        "\x1b[48;2;0;0;139m\x1b[38;2;255;255;255m"
    };
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    let mut position = 0;
    let mut active = false;
    let mut style = String::new();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' && chars.peek() == Some(&'[') {
            let mut sequence = String::from("\x1b[");
            chars.next();
            for code in chars.by_ref() {
                sequence.push(code);
                if code == 'm' {
                    break;
                }
            }
            out.push_str(&sequence);
            if sequence == "\x1b[0m" {
                style.clear();
            } else {
                style.push_str(&sequence);
            }
            if active {
                out.push_str(overlay);
            }
            continue;
        }
        if ranges.iter().any(|(from, _)| *from == position) {
            out.push_str(overlay);
            active = true;
        }
        out.push(ch);
        position += 1;
        if ranges.iter().any(|(_, end)| *end == position) {
            out.push_str("\x1b[0m");
            out.push_str(&style);
            active = false;
        }
    }
    out
}

struct TerminalGuard;

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = terminal::disable_raw_mode();
        let _ = execute!(io::stdout(), Show, LeaveAlternateScreen);
    }
}

pub(super) fn run(source: &str, path: &Path) -> io::Result<()> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "interactive Org explorer needs a terminal",
        ));
    }
    let (width, height) = terminal::size()?;
    terminal::enable_raw_mode()?;
    let _guard = TerminalGuard;
    let mut output = io::stdout();
    execute!(output, EnterAlternateScreen, Hide)?;
    let mut app = App::new(source, path, width as usize, height as usize);
    loop {
        app.draw(&mut output)?;
        match event::read()? {
            Event::Key(key) if app.key(key) => return Ok(()),
            Event::Resize(width, height) => app.reflow(width as usize, height as usize),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{highlight_matches, match_ranges, App};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::path::Path;

    fn app() -> App {
        App::new(
            "* First\nA banana.\n** Child\nA berry.\n* Second\nA banana again.\n",
            Path::new("x.org"),
            80,
            24,
        )
    }

    #[test]
    fn outline_navigation_and_folds_keep_the_selected_heading() {
        let mut app = app();
        app.next_heading();
        assert_eq!(app.heading_at_cursor().unwrap().title, "Child");
        app.parent_heading();
        assert_eq!(app.heading_at_cursor().unwrap().title, "First");
        app.set_fold(Some(true));
        assert!(app.view.text.contains("First ⤷"));
        assert!(!app.view.text.contains("Child"));
        app.set_fold(Some(false));
        assert!(app.view.text.contains("Child"));
        app.fold_top_levels();
        assert_eq!(app.view.headings.len(), 2);
        app.expand_all();
        assert_eq!(app.view.headings.len(), 3);
    }

    #[test]
    fn incremental_search_can_cancel_or_repeat() {
        let mut app = app();
        app.start_search(1);
        for ch in "banana".chars() {
            app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        let first = app.cursor;
        assert!(app.plain_lines[first].contains("banana"));
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        app.key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE));
        assert!(app.cursor > first);
        app.start_search(1);
        app.key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
        app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(app.search.is_none());
    }

    #[test]
    fn swiper_candidates_preview_and_accept_the_selected_line() {
        let mut app = app();
        app.key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        for ch in "banana".chars() {
            app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        assert_eq!(app.search.as_ref().unwrap().matches.len(), 2);
        let first = app.cursor;
        app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert!(app.cursor > first);
        let second = app.cursor;
        app.key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
        assert_eq!(app.cursor, first);
        assert_eq!(app.search.as_ref().unwrap().direction, -1);
        app.key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert_eq!(app.cursor, second);
        assert_eq!(app.search.as_ref().unwrap().direction, 1);
        app.key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
        app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.search.is_none());
        assert_eq!(app.cursor, second);
        assert_eq!(app.last_query, "banana");
    }

    #[test]
    fn swiper_control_g_cancels_before_it_exits_explorer() {
        let mut app = app();
        let origin = app.cursor;
        app.start_search(1);
        app.key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
        assert_ne!(app.cursor, origin);
        assert!(!app.key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL)));
        assert!(app.search.is_none());
        assert_eq!(app.cursor, origin);
        assert!(app.key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL)));
    }

    #[test]
    fn swiper_matches_ordered_words_and_unicode_case() {
        assert_eq!(
            match_ranges("One banana again", "ban aga").unwrap().len(),
            2
        );
        assert!(match_ranges("One banana again", "aga ban").is_none());
        assert_eq!(match_ranges("İstanbul", "i").unwrap()[0], (0, 1));
    }

    #[test]
    fn search_highlight_preserves_existing_color_escapes() {
        let line = "\x1b[1mBanana\x1b[0m bread";
        let result = highlight_matches(line, "banana bread", true);
        assert!(result.contains("\x1b[48;2;139;0;0m\x1b[38;2;255;255;255mBanana"));
        assert!(result.contains("\x1b[0m\x1b[1m"));
        assert!(result.contains("\x1b[48;2;139;0;0m\x1b[38;2;255;255;255mbread"));
        let repeated = highlight_matches("banana banana", "banana", false);
        assert_eq!(repeated.matches("\x1b[48;2;0;0;139m").count(), 2);
    }
}
