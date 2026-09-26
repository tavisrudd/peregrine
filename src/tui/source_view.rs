use super::{
    clip_ansi, display_path, file_link_bytes, search_line_in_bytes, visible_width, FileLink,
};
use bat::{
    line_range::{LineRange, LineRanges},
    Input, PrettyPrinter,
};
use crossterm::{cursor::MoveTo, queue, style::Print};
use std::{
    collections::{HashMap, HashSet},
    io::{self, Write},
    path::PathBuf,
    sync::mpsc,
    thread,
};

const CHUNK: usize = 128;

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
}

impl SourceView {
    pub(super) fn open(link: &FileLink, width: usize, height: usize) -> io::Result<Self> {
        let bytes = file_link_bytes(link)?;
        let total = bytes.iter().filter(|b| **b == b'\n').count()
            + usize::from(!bytes.is_empty() && !bytes.ends_with(b"\n"));
        let point = if let Some(line) = link.line {
            line
        } else if let Some(search) = &link.search {
            search_line_in_bytes(&bytes, search)?
        } else {
            1
        }
        .clamp(1, total.max(1));
        let viewport = height.saturating_sub(2);
        let top = point.saturating_sub(1).saturating_sub(viewport / 2);
        let path = link.path.clone();
        let (request_tx, request_rx) = mpsc::channel::<Request>();
        let (result_tx, result_rx) = mpsc::channel::<ResultChunk>();
        thread::spawn(move || {
            let mut printer = PrettyPrinter::new();
            printer
                .line_numbers(true)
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
        };
        view.request_visible();
        Ok(view)
    }

    fn viewport(&self) -> usize {
        self.height.saturating_sub(2)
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
            queue!(output, MoveTo(0, (row + 1) as u16), Print(painted))?;
        }
        let footer = format!("\x1b[48;2;35;36;40m\x1b[38;2;160;160;165m {} / {}  {}  Esc/q/b back · arrows/PageUp/PageDown scroll\x1b[0m",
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
            .line_numbers(true)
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
        assert!(super::super::strip_ansi(rows[0]).contains("line_129"));
        assert!(super::super::strip_ansi(rows[127]).contains("line_256"));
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
        assert!(String::from_utf8_lossy(&frame).contains("item_200"));
        std::fs::remove_file(path).unwrap();
    }
}
