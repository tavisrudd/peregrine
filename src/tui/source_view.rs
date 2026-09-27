use super::{
    clip_ansi, display_path, file_link_bytes, highlight_ranges, paint_hl_line,
    search_line_in_bytes, visible_width, FileLink, HeadingMatcher,
};
use crate::source_outline::{self, Symbol};
use bat::{
    line_range::{LineRange, LineRanges},
    Input, PrettyPrinter,
};
use crossterm::{
    cursor::MoveTo,
    event::{Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind},
    queue,
    style::Print,
};
use std::{
    collections::{HashMap, HashSet},
    io::{self, Write},
    path::PathBuf,
    sync::{mpsc, Arc},
    thread,
    time::{Duration, Instant},
};

const CHUNK: usize = 128;

struct SymbolPicker {
    query: String,
    matches: Vec<usize>,
    selected: usize,
    original_point: usize,
    original_top: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct SourceMark {
    line: usize,
    screen_offset: usize,
}

struct SourceMarkPicker {
    query: String,
    matches: Vec<usize>,
    selected: usize,
    origin: SourceMark,
}

struct Request {
    chunks: Vec<usize>,
    width: usize,
    epoch: u64,
}

struct ResultChunk {
    chunk: usize,
    width: usize,
    epoch: u64,
    rows: Result<Vec<String>, String>,
}

pub(super) struct SourceView {
    path: PathBuf,
    revision: Option<String>,
    pub(super) total: usize,
    top: usize,
    point: usize,
    width: usize,
    pub(super) height: usize,
    source: Arc<Vec<u8>>,
    line_starts: Vec<usize>,
    marks: Vec<SourceMark>,
    mark_picker: Option<SourceMarkPicker>,
    cache: HashMap<usize, Vec<String>>,
    pending: HashSet<usize>,
    request: mpsc::Sender<Request>,
    result: mpsc::Receiver<ResultChunk>,
    epoch: u64,
    error: Option<String>,
    outline: Vec<Symbol>,
    outline_result: mpsc::Receiver<Vec<Symbol>>,
    outline_ready: bool,
    picker: Option<SymbolPicker>,
    tree_only: bool,
    tree_selected: usize,
    tree_top: usize,
    last_tree_click: Option<(Instant, usize)>,
}

impl SourceView {
    pub(super) fn mark_key(&self) -> (PathBuf, Option<String>) {
        (self.path.clone(), self.revision.clone())
    }

    pub(super) fn take_marks(&mut self) -> Vec<SourceMark> {
        std::mem::take(&mut self.marks)
    }

    pub(super) fn restore_marks(&mut self, marks: Vec<SourceMark>) {
        self.marks = marks;
    }

    pub(super) fn open(link: &FileLink, width: usize, height: usize) -> io::Result<Self> {
        let bytes = file_link_bytes(link)?;
        let mut line_starts = Vec::new();
        if !bytes.is_empty() {
            line_starts.push(0);
            for (index, byte) in bytes.iter().enumerate() {
                if *byte == b'\n' && index + 1 < bytes.len() {
                    line_starts.push(index + 1);
                }
            }
        }
        let total = line_starts.len();
        let mut initial_outline = None;
        let point = if let Some(line) = link.line {
            line
        } else if let Some(search) = &link.search {
            if source_outline::is_structural_target(search) && source_outline::supports(&link.path)
            {
                let symbols = source_outline::parse(&link.path, &bytes);
                let line = source_outline::resolve_target(&symbols, search)
                    .map_err(io::Error::other)?
                    .expect("structural target resolves to a source line");
                initial_outline = Some(symbols);
                line
            } else {
                search_line_in_bytes(&bytes, search)?
            }
        } else {
            1
        }
        .clamp(1, total.max(1));
        let viewport = height.saturating_sub(2);
        let top = point.saturating_sub(1).saturating_sub(viewport / 2);
        let path = link.path.clone();
        let bytes = Arc::new(bytes);
        let (outline_tx, outline_rx) = mpsc::channel();
        let outline_bytes = Arc::clone(&bytes);
        let outline_path = path.clone();
        if let Some(symbols) = initial_outline {
            let _ = outline_tx.send(symbols);
        } else {
            thread::spawn(move || {
                let _ = outline_tx.send(source_outline::parse(&outline_path, &outline_bytes));
            });
        }
        let (request_tx, request_rx) = mpsc::channel::<Request>();
        let (result_tx, result_rx) = mpsc::channel::<ResultChunk>();
        let render_bytes = Arc::clone(&bytes);
        thread::spawn(move || {
            let mut printer = PrettyPrinter::new();
            printer
                .line_numbers(false)
                .grid(false)
                .header(false)
                .snip(false);
            while let Ok(mut request) = request_rx.recv() {
                while let Ok(newer) = request_rx.try_recv() {
                    request = newer;
                }
                for chunk in request.chunks {
                    let from = chunk * CHUNK + 1;
                    let to = (chunk + 1) * CHUNK;
                    let mut rendered = String::new();
                    printer
                        .input(Input::from_bytes(&render_bytes).name(&path))
                        .line_ranges(LineRanges::from(vec![LineRange::new(from, to)]))
                        .term_width(request.width.max(1));
                    let rows = printer
                        .print_with_writer(Some(&mut rendered))
                        .map(|_| rendered.lines().map(str::to_owned).collect())
                        .map_err(|error| error.to_string());
                    if result_tx
                        .send(ResultChunk {
                            chunk,
                            width: request.width,
                            epoch: request.epoch,
                            rows,
                        })
                        .is_err()
                    {
                        return;
                    }
                }
            }
        });
        let mut view = Self {
            path: link.path.clone(),
            revision: link.revision.clone(),
            total,
            top,
            point,
            width,
            height,
            source: Arc::clone(&bytes),
            line_starts,
            marks: Vec::new(),
            mark_picker: None,
            cache: HashMap::new(),
            pending: HashSet::new(),
            request: request_tx,
            result: result_rx,
            epoch: 0,
            error: None,
            outline: Vec::new(),
            outline_result: outline_rx,
            outline_ready: false,
            picker: None,
            tree_only: false,
            tree_selected: 0,
            tree_top: 0,
            last_tree_click: None,
        };
        view.request_visible();
        Ok(view)
    }

    fn viewport(&self) -> usize {
        self.height.saturating_sub(2 + self.picker_rows())
    }

    fn select_current_symbol(&mut self) {
        self.tree_selected = self
            .outline
            .partition_point(|symbol| symbol.line <= self.point)
            .saturating_sub(1);
        self.ensure_tree_visible();
    }

    fn ensure_tree_visible(&mut self) {
        let rows = self.height.saturating_sub(2).max(1);
        if self.tree_selected < self.tree_top {
            self.tree_top = self.tree_selected;
        } else if self.tree_selected >= self.tree_top + rows {
            self.tree_top = self.tree_selected + 1 - rows;
        }
    }

    fn move_tree(&mut self, delta: isize) {
        if !self.outline.is_empty() {
            self.tree_selected = self
                .tree_selected
                .saturating_add_signed(delta)
                .min(self.outline.len() - 1);
            self.ensure_tree_visible();
        }
    }

    fn accept_tree(&mut self) {
        if let Some(symbol) = self.outline.get(self.tree_selected) {
            let line = symbol.line;
            self.tree_only = false;
            self.jump_to(line);
        }
    }

    fn picker_rows(&self) -> usize {
        if self.picker.is_some() || self.mark_picker.is_some() {
            self.height.saturating_sub(3) / 2
        } else {
            0
        }
    }

    fn current_mark(&self) -> SourceMark {
        SourceMark {
            line: self.point,
            screen_offset: self.point.saturating_sub(1).saturating_sub(self.top),
        }
    }

    fn push_mark(&mut self, mark: SourceMark) {
        if self.marks.last() != Some(&mark) {
            self.marks.push(mark);
            if self.marks.len() > 64 {
                self.marks.remove(0);
            }
        }
    }

    fn restore_mark(&mut self, mark: SourceMark) {
        self.point = mark.line.clamp(1, self.total.max(1));
        self.top = self
            .point
            .saturating_sub(1)
            .saturating_sub(mark.screen_offset)
            .min(self.total.saturating_sub(self.viewport()));
        self.request_visible();
    }

    fn jump_to(&mut self, line: usize) {
        if line.clamp(1, self.total.max(1)) != self.point {
            self.push_mark(self.current_mark());
        }
        self.go_to(line);
    }

    fn source_line(&self, line: usize) -> String {
        let Some(&start) = self.line_starts.get(line.saturating_sub(1)) else {
            return String::new();
        };
        let end = self
            .line_starts
            .get(line)
            .copied()
            .unwrap_or(self.source.len());
        String::from_utf8_lossy(&self.source[start..end])
            .trim_end_matches(['\r', '\n'])
            .chars()
            .map(|ch| {
                if ch == '\t' {
                    ' '
                } else if ch.is_control() {
                    '�'
                } else {
                    ch
                }
            })
            .collect()
    }

    fn colored_source_line(&self, line: usize) -> String {
        let index = line.saturating_sub(1);
        self.cache
            .get(&(index / CHUNK))
            .and_then(|rows| rows.get(index % CHUNK))
            .cloned()
            .unwrap_or_else(|| self.source_line(line))
    }

    fn visible_mark_chunks(&self) -> Vec<usize> {
        let Some(picker) = &self.mark_picker else {
            return Vec::new();
        };
        let rows = self.picker_rows().saturating_sub(1);
        let first = picker
            .selected
            .saturating_sub(rows / 2)
            .min(picker.matches.len().saturating_sub(rows));
        picker.matches[first..]
            .iter()
            .take(rows)
            .map(|&index| self.marks[index].line.saturating_sub(1) / CHUNK)
            .collect()
    }

    fn refresh_mark_picker(&mut self) {
        let Some(picker) = &self.mark_picker else {
            return;
        };
        let terms: Vec<_> = picker
            .query
            .to_lowercase()
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        let matches = (0..self.marks.len())
            .rev()
            .filter(|index| {
                let mark = self.marks[*index];
                let text = format!("{} {}", mark.line, self.source_line(mark.line)).to_lowercase();
                terms.iter().all(|term| text.contains(term))
            })
            .collect();
        let picker = self.mark_picker.as_mut().unwrap();
        picker.matches = matches;
        picker.selected = picker.selected.min(picker.matches.len().saturating_sub(1));
        self.preview_mark_picker();
    }

    fn preview_mark_picker(&mut self) {
        let mark = self
            .mark_picker
            .as_ref()
            .and_then(|picker| picker.matches.get(picker.selected))
            .map(|index| self.marks[*index]);
        if let Some(mark) = mark {
            self.restore_mark(mark);
        }
    }

    fn refresh_picker(&mut self) {
        let Some(picker) = &mut self.picker else {
            return;
        };
        let terms: Vec<_> = picker
            .query
            .to_lowercase()
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        picker.matches = self
            .outline
            .iter()
            .enumerate()
            .filter(|(_, symbol)| {
                let haystack = symbol.qualified.to_lowercase();
                terms.iter().all(|term| haystack.contains(term))
            })
            .map(|(index, _)| index)
            .collect();
        picker.selected = picker.selected.min(picker.matches.len().saturating_sub(1));
        self.preview_picker();
    }

    fn preview_picker(&mut self) {
        let line = self
            .picker
            .as_ref()
            .and_then(|picker| picker.matches.get(picker.selected))
            .map(|index| self.outline[*index].line);
        if let Some(line) = line {
            self.go_to(line);
        }
    }

    fn request_visible(&mut self) {
        if self.total == 0 {
            return;
        }
        let first = self.top / CHUNK;
        let last = (self.top + self.viewport().saturating_sub(1)).min(self.total - 1) / CHUNK;
        let total_chunks = self.total.div_ceil(CHUNK);
        let mark_chunks = self.visible_mark_chunks();
        let needed: Vec<_> = (first..=last)
            .chain(first.checked_sub(1))
            .chain((last + 1 < total_chunks).then_some(last + 1))
            .chain(mark_chunks)
            .filter(|chunk| !self.cache.contains_key(chunk))
            .collect();
        if needed.is_empty() || needed.iter().all(|chunk| self.pending.contains(chunk)) {
            return;
        }
        self.epoch += 1;
        self.pending = needed.iter().copied().collect();
        let _ = self.request.send(Request {
            chunks: needed,
            width: self.width,
            epoch: self.epoch,
        });
    }

    pub(super) fn poll(&mut self) -> bool {
        let mut changed = false;
        if let Ok(outline) = self.outline_result.try_recv() {
            self.outline = outline;
            self.outline_ready = true;
            self.refresh_picker();
            if self.tree_only {
                self.select_current_symbol();
            }
            changed = true;
        }
        while let Ok(result) = self.result.try_recv() {
            if result.epoch != self.epoch || result.width != self.width {
                continue;
            }
            self.pending.remove(&result.chunk);
            match result.rows {
                Ok(rows) => {
                    self.cache.insert(result.chunk, rows);
                    changed = true;
                }
                Err(error) => {
                    self.error = Some(error);
                    changed = true;
                }
            }
        }
        if self.cache.len() > 16 {
            let center = self.top / CHUNK;
            let mark_chunks = self.visible_mark_chunks();
            self.cache
                .retain(|chunk, _| chunk.abs_diff(center) < 8 || mark_chunks.contains(chunk));
        }
        changed
    }

    pub(super) fn waiting(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Return true when the viewer should close.
    pub(super) fn handle(&mut self, input: Event) -> bool {
        if self.tree_only {
            match input {
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    if key.modifiers.contains(KeyModifiers::CONTROL)
                        && key.code == KeyCode::Char('g')
                        || matches!(key.code, KeyCode::Esc | KeyCode::Char('t'))
                    {
                        self.tree_only = false;
                        return false;
                    }
                    let page = self.height.saturating_sub(3).max(1) as isize;
                    match key.code {
                        KeyCode::Enter => self.accept_tree(),
                        KeyCode::Up | KeyCode::Char('j') => self.move_tree(-1),
                        KeyCode::Down | KeyCode::Char('k') => self.move_tree(1),
                        KeyCode::PageUp => self.move_tree(-page),
                        KeyCode::PageDown | KeyCode::Char(' ') => self.move_tree(page),
                        KeyCode::Char('g') => self.move_tree(-(self.outline.len() as isize)),
                        KeyCode::Char('G') => self.move_tree(self.outline.len() as isize),
                        _ => {}
                    }
                }
                Event::Mouse(mouse) => match mouse.kind {
                    MouseEventKind::ScrollUp => self.move_tree(-3),
                    MouseEventKind::ScrollDown => self.move_tree(3),
                    MouseEventKind::Down(MouseButton::Left)
                        if (1..self.height.saturating_sub(1)).contains(&(mouse.row as usize)) =>
                    {
                        let selected = self.tree_top + mouse.row as usize - 1;
                        if selected < self.outline.len() {
                            self.tree_selected = selected;
                            let now = Instant::now();
                            let double_click = self.last_tree_click.is_some_and(|(when, index)| {
                                index == selected
                                    && now.duration_since(when) < Duration::from_millis(400)
                            });
                            self.last_tree_click = Some((now, selected));
                            if double_click {
                                self.accept_tree();
                            }
                        }
                    }
                    _ => {}
                },
                Event::Resize(width, height) => self.resize(width as usize, height as usize),
                _ => {}
            }
            return false;
        }
        if self.mark_picker.is_some() {
            match input {
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    if key.code == KeyCode::Esc
                        || key.modifiers.contains(KeyModifiers::CONTROL)
                            && key.code == KeyCode::Char('g')
                    {
                        let origin = self.mark_picker.take().unwrap().origin;
                        self.restore_mark(origin);
                        return false;
                    }
                    if key.code == KeyCode::Enter {
                        let picker = self.mark_picker.take().unwrap();
                        if let Some(&index) = picker.matches.get(picker.selected) {
                            let mark = self.marks.remove(index);
                            self.marks.push(mark);
                            self.restore_mark(mark);
                        } else {
                            self.restore_mark(picker.origin);
                        }
                        return false;
                    }
                    let picker = self.mark_picker.as_mut().unwrap();
                    match key.code {
                        KeyCode::Up | KeyCode::Char('p')
                            if key.code == KeyCode::Up
                                || key.modifiers.contains(KeyModifiers::CONTROL) =>
                        {
                            picker.selected = picker.selected.saturating_sub(1);
                        }
                        KeyCode::Down | KeyCode::Char('n')
                            if key.code == KeyCode::Down
                                || key.modifiers.contains(KeyModifiers::CONTROL) =>
                        {
                            picker.selected =
                                (picker.selected + 1).min(picker.matches.len().saturating_sub(1));
                        }
                        KeyCode::Backspace => {
                            picker.query.pop();
                            picker.selected = 0;
                            self.refresh_mark_picker();
                            return false;
                        }
                        KeyCode::Char(ch)
                            if key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT =>
                        {
                            picker.query.push(ch);
                            picker.selected = 0;
                            self.refresh_mark_picker();
                            return false;
                        }
                        _ => return false,
                    }
                    self.preview_mark_picker();
                }
                Event::Mouse(mouse) => {
                    let rows = self.picker_rows().saturating_sub(1);
                    let start = 1 + self.viewport() + 1;
                    let picker = self.mark_picker.as_mut().unwrap();
                    match mouse.kind {
                        MouseEventKind::ScrollUp => {
                            picker.selected = picker.selected.saturating_sub(1)
                        }
                        MouseEventKind::ScrollDown => {
                            picker.selected =
                                (picker.selected + 1).min(picker.matches.len().saturating_sub(1))
                        }
                        MouseEventKind::Down(MouseButton::Left) => {
                            let first = picker
                                .selected
                                .saturating_sub(rows / 2)
                                .min(picker.matches.len().saturating_sub(rows));
                            if (start..start + rows).contains(&(mouse.row as usize)) {
                                picker.selected = first + mouse.row as usize - start;
                            }
                        }
                        _ => return false,
                    }
                    self.preview_mark_picker();
                }
                Event::Resize(width, height) => self.resize(width as usize, height as usize),
                _ => {}
            }
            return false;
        }
        if self.picker.is_some() {
            if let Event::Key(key) = input {
                if key.kind == KeyEventKind::Release {
                    return false;
                }
                if key.code == KeyCode::Esc
                    || key.modifiers.contains(KeyModifiers::CONTROL)
                        && key.code == KeyCode::Char('g')
                {
                    let picker = self.picker.take().unwrap();
                    self.point = picker.original_point;
                    self.top = picker.original_top;
                    self.request_visible();
                    return false;
                }
                if key.code == KeyCode::Enter {
                    let picker = self.picker.take().unwrap();
                    if picker.matches.is_empty() {
                        self.point = picker.original_point;
                        self.top = picker.original_top;
                    } else if self.point != picker.original_point {
                        self.push_mark(SourceMark {
                            line: picker.original_point,
                            screen_offset: picker
                                .original_point
                                .saturating_sub(1)
                                .saturating_sub(picker.original_top),
                        });
                    }
                    self.go_to(self.point);
                    return false;
                }
                if key.modifiers.contains(KeyModifiers::ALT) && key.code == KeyCode::Char('t') {
                    let picker = self.picker.as_mut().unwrap();
                    picker.query.clear();
                    picker.selected = 0;
                    self.refresh_picker();
                    return false;
                }
                let picker = self.picker.as_mut().unwrap();
                match key.code {
                    KeyCode::Up => picker.selected = picker.selected.saturating_sub(1),
                    KeyCode::Down => {
                        picker.selected =
                            (picker.selected + 1).min(picker.matches.len().saturating_sub(1))
                    }
                    KeyCode::Char('p') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        picker.selected = picker.selected.saturating_sub(1)
                    }
                    KeyCode::Char('n') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        picker.selected =
                            (picker.selected + 1).min(picker.matches.len().saturating_sub(1))
                    }
                    KeyCode::Backspace => {
                        picker.query.pop();
                        picker.selected = 0;
                        self.refresh_picker();
                        return false;
                    }
                    KeyCode::Char(c)
                        if key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT =>
                    {
                        picker.query.push(c);
                        picker.selected = 0;
                        self.refresh_picker();
                        return false;
                    }
                    _ => return false,
                }
                self.preview_picker();
            }
            return false;
        }
        match input {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                if key.modifiers.contains(KeyModifiers::ALT) && key.code == KeyCode::Char('t') {
                    self.picker = Some(SymbolPicker {
                        query: String::new(),
                        matches: Vec::new(),
                        selected: 0,
                        original_point: self.point,
                        original_top: self.top,
                    });
                    self.refresh_picker();
                    return false;
                }
                if key.modifiers.is_empty() && key.code == KeyCode::Char('t') {
                    self.tree_only = true;
                    self.select_current_symbol();
                    return false;
                }
                if key.modifiers.is_empty() && key.code == KeyCode::Char('r') {
                    if !self.marks.is_empty() {
                        self.mark_picker = Some(SourceMarkPicker {
                            query: String::new(),
                            matches: Vec::new(),
                            selected: 0,
                            origin: self.current_mark(),
                        });
                        self.refresh_mark_picker();
                    }
                    return false;
                }
                if key.modifiers.is_empty() && key.code == KeyCode::Char('b') {
                    if let Some(mark) = self.marks.pop() {
                        self.restore_mark(mark);
                        return false;
                    }
                }
                if matches!(
                    key.code,
                    KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('b')
                ) || key.modifiers.contains(KeyModifiers::CONTROL)
                    && key.code == KeyCode::Char('g')
                {
                    return true;
                }
                let page = self.height.saturating_sub(3).max(1) as isize;
                match key.code {
                    KeyCode::Up | KeyCode::Char('j') => self.scroll(-1),
                    KeyCode::Down | KeyCode::Char('k') => self.scroll(1),
                    KeyCode::PageUp => self.scroll(-page),
                    KeyCode::PageDown | KeyCode::Char(' ') => self.scroll(page),
                    KeyCode::Char('g') => self.jump_to(1),
                    KeyCode::Char('G') => self.jump_to(self.total),
                    _ => {}
                }
            }
            Event::Mouse(mouse) => match mouse.kind {
                MouseEventKind::ScrollUp => self.scroll(-3),
                MouseEventKind::ScrollDown => self.scroll(3),
                MouseEventKind::Down(MouseButton::Left)
                    if (1..=self.viewport()).contains(&(mouse.row as usize)) =>
                {
                    let line = self.top + mouse.row as usize;
                    if line <= self.total && line != self.point {
                        self.push_mark(self.current_mark());
                        self.point = line;
                    }
                }
                _ => {}
            },
            Event::Resize(width, height) => self.resize(width as usize, height as usize),
            _ => {}
        }
        false
    }

    pub(super) fn resize(&mut self, width: usize, height: usize) {
        if self.width != width {
            self.cache.clear();
            self.pending.clear();
        }
        self.width = width;
        self.height = height;
        self.top = self.top.min(self.total.saturating_sub(self.viewport()));
        if self.tree_only {
            self.ensure_tree_visible();
        } else {
            self.request_visible();
        }
    }

    pub(super) fn scroll(&mut self, delta: isize) {
        let previous = self.top;
        self.top = self
            .top
            .saturating_add_signed(delta)
            .min(self.total.saturating_sub(self.viewport()));
        self.point = self
            .point
            .saturating_add_signed(self.top as isize - previous as isize)
            .clamp(1, self.total.max(1));
        self.request_visible();
    }

    pub(super) fn go_to(&mut self, line: usize) {
        self.point = line.clamp(1, self.total.max(1));
        self.top = self
            .point
            .saturating_sub(1)
            .saturating_sub(self.viewport() / 2)
            .min(self.total.saturating_sub(self.viewport()));
        self.request_visible();
    }

    pub(super) fn draw(&mut self, output: &mut impl Write) -> io::Result<()> {
        let label = display_path(&self.path);
        let revision = self
            .revision
            .as_deref()
            .map_or(String::new(), |rev| format!(" @ {rev}"));
        let header = clip_ansi(
            &format!(
                "\x1b[48;2;24;26;30m\x1b[38;2;210;180;140m{}{}\x1b[0m",
                label, revision
            ),
            self.width,
        );
        let header = format!(
            "\x1b[48;2;24;26;30m{header}{}\x1b[0m",
            " ".repeat(self.width.saturating_sub(visible_width(&header)))
        );
        queue!(output, MoveTo(0, 0), Print(header))?;
        if self.tree_only {
            let rows = self.height.saturating_sub(2);
            if self.outline.is_empty() && rows > 0 {
                let status = if self.outline_ready {
                    "No symbols found"
                } else {
                    "Parsing outline…"
                };
                queue!(output, MoveTo(0, 1), Print(status))?;
            }
            for row in 0..rows {
                let Some(symbol) = self.outline.get(self.tree_top + row) else {
                    break;
                };
                let text = format!(
                    "\x1b[38;2;125;128;136m{:>5}\x1b[0m  {}\x1b[38;2;82;174;223m{}\x1b[0m",
                    symbol.line,
                    "  ".repeat(symbol.depth.min(24)),
                    symbol.label
                );
                let text = clip_ansi(&text, self.width.saturating_sub(1));
                let text = if self.tree_top + row == self.tree_selected {
                    paint_hl_line(&text, self.width.saturating_sub(1))
                } else {
                    text
                };
                queue!(output, MoveTo(0, (row + 1) as u16), Print(text))?;
            }
            return self.draw_footer(output);
        }
        for row in 0..self.viewport() {
            let index = self.top + row;
            if index >= self.total {
                break;
            }
            let chunk = index / CHUNK;
            let offset = index % CHUNK;
            let line = self.cache.get(&chunk).and_then(|rows| rows.get(offset));
            let painted = if let Some(line) = line {
                clip_ansi(line, self.width.saturating_sub(1))
            } else if let Some(error) = &self.error {
                if row == 0 {
                    format!("\x1b[31m{error}\x1b[0m")
                } else {
                    String::new()
                }
            } else if row == 0 {
                "\x1b[38;2;137;140;145mHighlighting…\x1b[0m".to_owned()
            } else {
                String::new()
            };
            let painted = if index + 1 == self.point {
                paint_hl_line(&painted, self.width.saturating_sub(1))
            } else {
                painted
            };
            queue!(output, MoveTo(0, (row + 1) as u16), Print(painted))?;
        }
        if let Some(picker) = &self.picker {
            let first_row = 1 + self.viewport();
            let prompt = format!(
                "\x1b[38;2;82;174;223m{}/{}  Imenu: \x1b[0m{}",
                picker.selected.saturating_add(1).min(picker.matches.len()),
                picker.matches.len(),
                picker.query
            );
            queue!(
                output,
                MoveTo(0, first_row as u16),
                Print(clip_ansi(&prompt, self.width))
            )?;
            let list_rows = self.picker_rows().saturating_sub(1);
            if picker.matches.is_empty() && list_rows > 0 {
                let status = if self.outline_ready {
                    "No matching symbols"
                } else {
                    "Parsing outline…"
                };
                queue!(
                    output,
                    MoveTo(0, (first_row + 1) as u16),
                    Print(format!("\x1b[38;2;125;128;136m{status}\x1b[0m"))
                )?;
            }
            let start = picker
                .selected
                .saturating_sub(list_rows / 2)
                .min(picker.matches.len().saturating_sub(list_rows));
            for row in 0..list_rows {
                if picker.matches.is_empty() && row == 0 {
                    continue;
                }
                let text = picker.matches.get(start + row).map_or(String::new(), |index| {
                    let symbol = &self.outline[*index];
                    let selected = picker.matches.get(picker.selected) == Some(index);
                    let bg = if selected { "\x1b[48;2;48;54;67m" } else { "\x1b[49m" };
                    format!("{bg}\x1b[38;2;125;128;136m{:>5} \x1b[0m{bg}{}\x1b[38;2;82;174;223m{}\x1b[0m",
                        symbol.line, "  ".repeat(symbol.depth.min(12)), symbol.label)
                });
                queue!(
                    output,
                    MoveTo(0, (first_row + row + 1) as u16),
                    Print(clip_ansi(&text, self.width))
                )?;
            }
        }
        if let Some(picker) = &self.mark_picker {
            let first_row = 1 + self.viewport();
            let count = picker.matches.len();
            let prompt = format!(
                "\x1b[38;2;82;174;223m{}/{}  Marks: \x1b[0m{}",
                if count == 0 { 0 } else { picker.selected + 1 },
                count,
                picker.query
            );
            queue!(
                output,
                MoveTo(0, first_row as u16),
                Print(clip_ansi(&prompt, self.width))
            )?;
            let rows = self.picker_rows().saturating_sub(1);
            let first = picker
                .selected
                .saturating_sub(rows / 2)
                .min(count.saturating_sub(rows));
            let matcher = HeadingMatcher::new(&picker.query);
            for (row, &index) in picker.matches[first..].iter().take(rows).enumerate() {
                let mark = self.marks[index];
                let mut line = self.colored_source_line(mark.line);
                if line.trim().is_empty() {
                    line = "⟨blank line⟩".to_owned();
                }
                let plain = format!("{:>5}  {}", mark.line, super::strip_ansi(&line));
                let colored = format!("\x1b[38;2;125;128;136m{:>5}\x1b[0m  {line}", mark.line);
                let colored = highlight_ranges(
                    &colored,
                    matcher.ranges(&plain).unwrap_or_default(),
                    first + row == picker.selected,
                );
                let colored = clip_ansi(&colored, self.width.saturating_sub(1));
                let colored = if first + row == picker.selected {
                    paint_hl_line(&colored, self.width.saturating_sub(1))
                } else {
                    colored
                };
                queue!(
                    output,
                    MoveTo(0, (first_row + row + 1) as u16),
                    Print(colored)
                )?;
            }
        }
        self.draw_footer(output)
    }

    fn draw_footer(&self, output: &mut impl Write) -> io::Result<()> {
        let footer = if self.tree_only {
            format!("\x1b[48;2;35;36;40m\x1b[38;2;160;160;165m {} / {} symbols  t/Esc contents · Enter jump · j/k select\x1b[0m",
                if self.outline.is_empty() { 0 } else { self.tree_selected + 1 }, self.outline.len())
        } else {
            format!("\x1b[48;2;35;36;40m\x1b[38;2;160;160;165m {} / {}  {}  Esc/q back · b mark/back · r marks · t tree · M-t imenu\x1b[0m",
            self.point, self.total, self.path.file_name().unwrap_or_default().to_string_lossy())
        };
        let footer = clip_ansi(&footer, self.width);
        let footer = format!(
            "\x1b[48;2;35;36;40m{footer}{}\x1b[0m",
            " ".repeat(self.width.saturating_sub(visible_width(&footer)))
        );
        queue!(
            output,
            MoveTo(0, self.height.saturating_sub(1) as u16),
            Print(footer)
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bat_range_has_one_row_per_source_line() {
        let source = (1..=260)
            .map(|i| format!("let line_{i} = {i};\n"))
            .collect::<String>();
        let mut printer = PrettyPrinter::new();
        let mut output = String::new();
        printer
            .line_numbers(false)
            .grid(false)
            .header(false)
            .snip(false)
            .input(Input::from_bytes(source.as_bytes()).name("example.rs"))
            .line_ranges(LineRanges::from(vec![LineRange::new(129, 256)]))
            .term_width(80);
        printer.print_with_writer(Some(&mut output)).unwrap();
        let rows: Vec<_> = output.lines().collect();
        assert_eq!(rows.len(), 128);
        assert!(output.contains("\x1b[38;2;"), "bat must emit syntax colors");
        assert!(super::super::strip_ansi(rows[0])
            .trim_start()
            .starts_with("let line_129"));
        assert!(super::super::strip_ansi(rows[127]).contains("line_256"));

        let fixture = include_str!("../../examples/link-test/source.rs");
        output.clear();
        printer
            .input(Input::from_bytes(fixture.as_bytes()).name("source.rs"))
            .line_ranges(LineRanges::from(vec![LineRange::new(129, 256)]))
            .term_width(48);
        printer.print_with_writer(Some(&mut output)).unwrap();
        assert_eq!(
            output.lines().count(),
            128,
            "bat rows must match raw source lines"
        );
    }

    #[test]
    fn source_link_opens_at_target_and_loads_visible_chunk() {
        let path = std::env::temp_dir()
            .join(format!(
                "ov-embedded-source-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos(),
            ))
            .with_extension("rs");
        let source = (1..=300)
            .map(|i| format!("let item_{i} = {i};\n"))
            .collect::<String>();
        std::fs::write(&path, source).unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: Some(200),
            search: None,
        };
        let mut view = SourceView::open(&link, 80, 24).unwrap();
        assert_eq!(view.point, 200);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while view.waiting() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
            view.poll();
        }
        assert!(!view.waiting());
        let mut frame = Vec::new();
        view.draw(&mut frame).unwrap();
        let frame = String::from_utf8_lossy(&frame);
        assert!(frame.contains("item_200"));
        assert!(frame.contains("\x1b[48;2;42;46;56m"));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn source_links_resolve_nested_rust_symbols_to_declarations() {
        let fixture =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/link-test/links.org");
        let source = std::fs::read_to_string(fixture.with_file_name("source.rs")).unwrap();
        for (target, declaration) in [
            ("file:source.rs::*source_marker", "pub fn source_marker"),
            (
                "file:source.rs::symbol:graph/algorithms/shortest_route",
                "pub fn shortest_route",
            ),
            ("file:source.rs::symbol:protocol/decode", "pub fn decode"),
            (
                "file:source.rs::symbol:tests/frame_round_trip_and_truncation",
                "fn frame_round_trip_and_truncation",
            ),
        ] {
            let link = super::super::file_link_target(&fixture, target).unwrap();
            let view = SourceView::open(&link, 80, 24).unwrap();
            let expected = source
                .lines()
                .position(|line| line.contains(declaration))
                .unwrap()
                + 1;
            assert_eq!(view.point, expected, "{target}");
        }
    }

    #[test]
    fn structural_link_skips_earlier_text_mentions() {
        let path = std::env::temp_dir()
            .join(format!("ov-source-symbol-{}", std::process::id()))
            .with_extension("rs");
        std::fs::write(&path, "// run is mentioned here\nmod api { fn run() {} }\n").unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: None,
            search: Some("symbol:api/run".to_owned()),
        };
        assert_eq!(SourceView::open(&link, 80, 24).unwrap().point, 2);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn imenu_picker_filters_nested_symbols_and_restores_on_cancel() {
        let path = std::env::temp_dir()
            .join(format!("ov-imenu-{}", std::process::id()))
            .with_extension("rs");
        std::fs::write(
            &path,
            "mod api {\n struct Item;\n impl Item { fn run(&self) {} }\n}\n",
        )
        .unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: Some(4),
            search: None,
        };
        let mut view = SourceView::open(&link, 80, 24).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while view.outline.is_empty() && std::time::Instant::now() < deadline {
            view.poll();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(view
            .outline
            .iter()
            .any(|symbol| symbol.depth > 0 && symbol.label.contains("run")));
        view.handle(Event::Key(crossterm::event::KeyEvent::new(
            KeyCode::Char('t'),
            KeyModifiers::ALT,
        )));
        for c in "api run".chars() {
            view.handle(Event::Key(crossterm::event::KeyEvent::new(
                KeyCode::Char(c),
                KeyModifiers::NONE,
            )));
        }
        assert_eq!(view.picker.as_ref().unwrap().matches.len(), 1);
        assert_eq!(view.point, 3);
        view.handle(Event::Key(crossterm::event::KeyEvent::new(
            KeyCode::Esc,
            KeyModifiers::NONE,
        )));
        assert_eq!(view.point, 4);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn source_marks_support_back_and_searchable_ring_preview() {
        let path = std::env::temp_dir()
            .join(format!("ov-source-marks-{}", std::process::id()))
            .with_extension("rs");
        let source = (1..=40)
            .map(|line| format!("let item_{line} = {line};\n"))
            .collect::<String>();
        std::fs::write(&path, source).unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: Some(10),
            search: None,
        };
        let mut view = SourceView::open(&link, 80, 12).unwrap();
        let key = |code| Event::Key(crossterm::event::KeyEvent::new(code, KeyModifiers::NONE));
        view.handle(key(KeyCode::Char('g')));
        view.handle(key(KeyCode::Char('G')));
        assert_eq!(
            view.marks.iter().map(|mark| mark.line).collect::<Vec<_>>(),
            vec![10, 1]
        );
        view.handle(key(KeyCode::Char('r')));
        assert_eq!(view.point, 1);
        for ch in "item_10".chars() {
            view.handle(key(KeyCode::Char(ch)));
        }
        assert_eq!(view.mark_picker.as_ref().unwrap().matches, vec![0]);
        assert_eq!(view.point, 10);
        let deadline = Instant::now() + Duration::from_secs(5);
        while view.waiting() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
            view.poll();
        }
        assert!(
            view.colored_source_line(10).contains("\x1b[38;2;"),
            "mark results should reuse bat syntax colors"
        );
        let mut frame = Vec::new();
        view.draw(&mut frame).unwrap();
        assert!(String::from_utf8_lossy(&frame).contains("item_10"));
        view.handle(key(KeyCode::Esc));
        assert_eq!(view.point, 40);
        view.handle(key(KeyCode::Char('r')));
        for ch in "item_10".chars() {
            view.handle(key(KeyCode::Char(ch)));
        }
        view.handle(key(KeyCode::Enter));
        assert_eq!(view.point, 10);
        assert_eq!(
            view.marks.iter().map(|mark| mark.line).collect::<Vec<_>>(),
            vec![1, 10]
        );
        let marks = view.take_marks();
        let mut reopened = SourceView::open(&link, 80, 12).unwrap();
        reopened.restore_marks(marks);
        reopened.handle(key(KeyCode::Char('r')));
        assert_eq!(reopened.mark_picker.as_ref().unwrap().matches.len(), 2);
        reopened.handle(key(KeyCode::Esc));
        view = reopened;
        view.handle(key(KeyCode::Char('b')));
        assert_eq!(view.point, 10);
        view.handle(key(KeyCode::Char('b')));
        assert_eq!(view.point, 1);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn imenu_accept_and_mouse_selection_push_source_marks() {
        let path = std::env::temp_dir()
            .join(format!("ov-source-mark-input-{}", std::process::id()))
            .with_extension("rs");
        std::fs::write(&path, "// start\nfn target() {}\nfn later() {}\n").unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: Some(1),
            search: None,
        };
        let mut view = SourceView::open(&link, 80, 12).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while view.outline.is_empty() && std::time::Instant::now() < deadline {
            view.poll();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        view.handle(Event::Key(crossterm::event::KeyEvent::new(
            KeyCode::Char('t'),
            KeyModifiers::ALT,
        )));
        view.handle(Event::Key(crossterm::event::KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        )));
        assert_eq!(view.point, 2);
        assert_eq!(view.marks.last().unwrap().line, 1);
        view.handle(Event::Mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 1,
            row: 3,
            modifiers: KeyModifiers::NONE,
        }));
        assert_eq!(view.point, 3);
        assert_eq!(view.marks.last().unwrap().line, 2);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn source_tree_shows_symbols_and_enter_jumps_with_a_mark() {
        let path = std::env::temp_dir()
            .join(format!("ov-source-tree-{}", std::process::id()))
            .with_extension("rs");
        std::fs::write(
            &path,
            "mod inner {\n    pub fn first() {}\n    pub fn second() {}\n}\n",
        )
        .unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: Some(2),
            search: None,
        };
        let mut view = SourceView::open(&link, 80, 12).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !view.outline_ready && Instant::now() < deadline {
            view.poll();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(view.outline_ready);
        let key = |code| Event::Key(crossterm::event::KeyEvent::new(code, KeyModifiers::NONE));
        view.handle(key(KeyCode::Char('t')));
        assert!(view.tree_only);
        let mut frame = Vec::new();
        view.draw(&mut frame).unwrap();
        let frame = String::from_utf8(frame).unwrap();
        assert!(frame.contains("fn first"));
        assert!(frame.contains("fn second"));
        view.handle(key(KeyCode::Down));
        view.handle(key(KeyCode::Enter));
        assert!(!view.tree_only);
        assert_eq!(view.point, 3);
        assert_eq!(view.marks.last().unwrap().line, 2);
        view.handle(key(KeyCode::Char('t')));
        view.handle(key(KeyCode::Esc));
        assert!(!view.tree_only);
        assert_eq!(view.point, 3);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn mark_picker_highlights_distant_source_lines_asynchronously() {
        let path = std::env::temp_dir()
            .join(format!("ov-source-mark-colors-{}", std::process::id()))
            .with_extension("rs");
        let source = (1..=300)
            .map(|line| format!("let item_{line} = {line};\n"))
            .collect::<String>();
        std::fs::write(&path, source).unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: Some(150),
            search: None,
        };
        let mut view = SourceView::open(&link, 80, 12).unwrap();
        let key = |code| Event::Key(crossterm::event::KeyEvent::new(code, KeyModifiers::NONE));
        view.handle(key(KeyCode::Char('g')));
        view.handle(key(KeyCode::Char('G')));
        view.handle(key(KeyCode::Char('r')));
        let deadline = Instant::now() + Duration::from_secs(5);
        while view.waiting() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
            view.poll();
        }
        assert!(
            view.cache.contains_key(&1),
            "distant mark chunk should load"
        );
        assert!(view.colored_source_line(150).contains("\x1b[38;2;"));
        std::fs::remove_file(path).unwrap();
    }
}
