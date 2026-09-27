use super::{
    clip_ansi, display_path, file_link_bytes, paint_hl_line, search_line_in_bytes, visible_width,
    FileLink,
};
use crate::source_outline::{self, Symbol};
use bat::{
    line_range::{LineRange, LineRanges},
    Input, PrettyPrinter,
};
use crossterm::{
    cursor::MoveTo,
    event::{Event, KeyCode, KeyEventKind, KeyModifiers, MouseEventKind},
    queue,
    style::Print,
};
use std::{
    collections::{HashMap, HashSet},
    io::{self, Write},
    path::PathBuf,
    sync::{mpsc, Arc},
    thread,
};

const CHUNK: usize = 128;

struct SymbolPicker {
    query: String,
    matches: Vec<usize>,
    selected: usize,
    original_point: usize,
    original_top: usize,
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
}

impl SourceView {
    pub(super) fn open(link: &FileLink, width: usize, height: usize) -> io::Result<Self> {
        let bytes = file_link_bytes(link)?;
        let total = bytes.iter().filter(|b| **b == b'\n').count()
            + usize::from(!bytes.is_empty() && !bytes.ends_with(b"\n"));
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
                        .input(Input::from_bytes(&bytes).name(&path))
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
        };
        view.request_visible();
        Ok(view)
    }

    fn viewport(&self) -> usize {
        self.height.saturating_sub(2 + self.picker_rows())
    }

    fn picker_rows(&self) -> usize {
        if self.picker.is_some() {
            self.height.saturating_sub(3) / 2
        } else {
            0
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
        let needed: Vec<_> = (first..=last)
            .chain(first.checked_sub(1))
            .chain((last + 1 < total_chunks).then_some(last + 1))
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
            self.cache.retain(|chunk, _| chunk.abs_diff(center) < 8);
        }
        changed
    }

    pub(super) fn waiting(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Return true when the viewer should close.
    pub(super) fn handle(&mut self, input: Event) -> bool {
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
                    self.picker = None;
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
                    KeyCode::Char('g') => self.go_to(1),
                    KeyCode::Char('G') => self.go_to(self.total),
                    _ => {}
                }
            }
            Event::Mouse(mouse) => match mouse.kind {
                MouseEventKind::ScrollUp => self.scroll(-3),
                MouseEventKind::ScrollDown => self.scroll(3),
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
        self.request_visible();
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
        let footer = format!("\x1b[48;2;35;36;40m\x1b[38;2;160;160;165m {} / {}  {}  Esc/q/b back · arrows/PageUp/PageDown scroll · M-t imenu\x1b[0m",
            self.point, self.total, self.path.file_name().unwrap_or_default().to_string_lossy());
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
}
