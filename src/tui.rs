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
    "/, Ctrl-S, Ctrl-R  incremental search",
    "n / N               next / previous search match",
    "?                   toggle help",
    "q, Esc, Ctrl-G      exit",
];

#[derive(Clone)]
struct Search {
    query: String,
    origin: usize,
    direction: i8,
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
        self.height.saturating_sub(4).max(1)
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
        let needle = query.to_lowercase();
        self.plain_lines
            .iter()
            .enumerate()
            .filter_map(|(row, line)| line.to_lowercase().contains(&needle).then_some(row))
            .collect()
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
        self.search = Some(Search {
            query: String::new(),
            origin: self.cursor,
            direction,
        });
    }

    fn edit_search(&mut self, key: KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            match key.code {
                KeyCode::Char('s') => {
                    if let Some(search) = &self.search {
                        self.jump_match(&search.query.clone(), self.cursor, 1, false);
                    }
                }
                KeyCode::Char('r') => {
                    if let Some(search) = &self.search {
                        self.jump_match(&search.query.clone(), self.cursor, -1, false);
                    }
                }
                _ => {}
            }
            return;
        }
        match key.code {
            KeyCode::Esc => {
                if let Some(search) = self.search.take() {
                    self.cursor = search.origin;
                    self.ensure_visible();
                }
            }
            KeyCode::Enter => {
                if let Some(search) = self.search.take() {
                    if !search.query.is_empty() {
                        self.last_query = search.query;
                    }
                }
            }
            KeyCode::Backspace => {
                if let Some(search) = &mut self.search {
                    search.query.pop();
                }
                self.refresh_search();
            }
            KeyCode::Char(ch) => {
                if let Some(search) = &mut self.search {
                    search.query.push(ch);
                }
                self.refresh_search();
            }
            _ => {}
        }
    }

    fn refresh_search(&mut self) {
        if let Some(search) = &self.search {
            let (query, origin, direction) =
                (search.query.clone(), search.origin, search.direction);
            if query.is_empty() {
                self.cursor = origin;
                self.ensure_visible();
            } else {
                self.jump_match(&query, origin, direction, true);
            }
        }
    }

    fn active_query(&self) -> &str {
        self.search
            .as_ref()
            .map_or(&self.last_query, |search| &search.query)
    }

    fn status(&self) -> String {
        if let Some(search) = &self.search {
            let matches = self.matches(&search.query);
            return format!(
                "I-search {}: {}  {}/{}",
                if search.direction >= 0 {
                    "forward"
                } else {
                    "backward"
                },
                search.query,
                matches
                    .iter()
                    .position(|row| *row == self.cursor)
                    .map_or(0, |n| n + 1),
                matches.len()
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
        let matches: HashSet<usize> = self.matches(&query).into_iter().collect();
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
                    highlight_matches(&self.lines[row], &query)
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

fn highlight_matches(text: &str, query: &str) -> String {
    if query.is_empty() {
        return text.to_owned();
    }
    let plain = strip_ansi(text);
    let lower = plain.to_lowercase();
    let needle = query.to_lowercase();
    let mut ranges = Vec::new();
    for (start, _) in lower.match_indices(&needle) {
        let from = lower[..start].chars().count();
        ranges.push((from, from + needle.chars().count()));
    }
    if ranges.is_empty() {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    let mut position = 0;
    let mut active = false;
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
            if active {
                out.push_str("\x1b[7m");
            }
            continue;
        }
        if ranges.iter().any(|(from, _)| *from == position) {
            out.push_str("\x1b[7m");
            active = true;
        }
        out.push(ch);
        position += 1;
        if ranges.iter().any(|(_, end)| *end == position) {
            out.push_str("\x1b[27m");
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
    use super::{highlight_matches, App};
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
    fn search_highlight_preserves_existing_color_escapes() {
        let line = "\x1b[1mBanana\x1b[0m bread";
        let result = highlight_matches(line, "banana bread");
        assert!(result.contains("\x1b[7mBanana"));
        assert!(result.contains("\x1b[0m\x1b[7m"));
    }
}
