//! Chunked syntax highlighting with syntect state checkpoints.
//!
//! The worker parses a source file at most once from the top. The parse and
//! highlight state at the start of every chunk it has passed is kept, so any
//! earlier chunk is re-highlighted from its own checkpoint and a later one
//! only continues from the furthest point reached. Far rows can first be
//! highlighted approximately from a nearby line, outside that exact parse, or
//! for a mode with a tree-sitter colour capability from a window parse
//! ([`ts_colour`]). Rows are written in the
//! exact form bat's printer uses (no wrapping, no decorations), and typed rows
//! come from the same regions, so the two displays cannot disagree.

use std::{
    fmt::Write as _,
    ops::Range,
    path::Path,
    sync::Arc,
    sync::{Mutex, OnceLock},
};

use bat::{assets::HighlightingAssets, SyntaxMapping};
use syntect::{
    highlighting::{
        Color, FontStyle, HighlightIterator, HighlightState, Highlighter, Style, Theme,
    },
    parsing::{ParseState, ScopeStack, SyntaxReference, SyntaxSet},
};

use super::typed_syntax::{SyntaxChunk, TypedChunkBuilder};
use crate::ts_highlight::TreeSitterColour;
use crate::tui::faces::{SyntaxFaces, SyntaxTheme};

/// Colour one bounded excerpt on its worker using the source view's grammars.
/// A snippet starts a fresh parser: multiline context before it is unavailable.
pub(crate) fn highlight_excerpt(
    text: &str,
    path: &Path,
    syntax: Option<SyntaxTheme>,
    permit: &crate::worker::WorkerPermit,
) -> Option<String> {
    permit.check().ok()?;
    if text.is_empty() || text.len() > 1024 || text.contains(['\n', '\r', '\x1b']) {
        return None;
    }
    // Source workers already guard bat grammar panics; an optional excerpt
    // must use the same plaintext fallback rather than fail the directory query.
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let assets = Assets::load();
        let mode = crate::mode::mode_for(path);
        let mut highlighter = assets
            .highlighter_with_fallback(
                text.as_bytes(),
                None,
                path,
                mode.highlight().syntax(),
                mode.highlight().fallback_syntax(),
                syntax,
            )
            .ok()?;
        highlighter
            .highlight_visible(0, &[0], false)
            .ok()?
            .rows
            .into_iter()
            .next()
    }))
    .ok()
    .flatten();
    permit.check().ok()?;
    // Grammar/printer normalization must not invalidate content-match offsets.
    result.filter(|styled| ov_text::strip_ansi(styled) == text)
}

/// bat skips syntax highlighting on lines longer than this.
const LONG_LINE: usize = 16 * 1024;

/// One highlighted chunk: bat-compatible ANSI rows, and typed rows when the
/// caller asked for them.
pub(super) struct HighlightedChunk {
    pub(super) rows: Vec<String>,
    pub(super) typed: Option<SyntaxChunk>,
}

/// Immutable grammars shared by syntect source workers. Bat's lazy asset
/// wrapper is not Sync, so only its path-mapping lookup is locked; parsing
/// uses the shared, thread-safe SyntaxSet without that lock.
struct SharedAssets {
    syntax_set: SyntaxSet,
    mappings: Mutex<HighlightingAssets>,
}

static DEFAULT_THEME: OnceLock<Theme> = OnceLock::new();

/// The colours of `syntax`, else bat's default theme. Only that theme is
/// unpacked, not bat's syntax set, so a tree-sitter source loads no grammar
/// assets.
pub(super) fn theme(syntax: Option<SyntaxTheme>) -> &'static Theme {
    syntax.map_or_else(
        || DEFAULT_THEME.get_or_init(|| HighlightingAssets::from_binary().get_theme("").clone()),
        SyntaxTheme::theme,
    )
}

/// Load the active syntax theme on a worker unless it is loaded, so the
/// first highlighter of a picker's preview finds it ready rather than
/// deserializing it on the preview's key path.
pub(super) fn prefetch_theme() {
    let syntax = crate::tui::faces::syntax_colours().theme;
    let loaded = syntax.map_or_else(|| DEFAULT_THEME.get().is_some(), SyntaxTheme::is_loaded);
    if !loaded {
        // Loading never polls for cancellation; dropping the job leaves it
        // to finish.
        drop(crate::worker::WorkerJob::spawn("Syntax theme", move |_| {
            theme(syntax);
            Ok(())
        }));
    }
}

pub(super) struct Assets {
    shared: &'static SharedAssets,
}

static ASSETS: OnceLock<SharedAssets> = OnceLock::new();

impl Assets {
    /// Start loading the assets in the background, unless they are loaded,
    /// so a view under construction finds them ready. A highlighter that
    /// asks first waits for the same load.
    pub(super) fn prefetch() {
        if ASSETS.get().is_none() {
            // Loading never polls for cancellation, so dropping the job
            // leaves it to finish.
            drop(crate::worker::WorkerJob::spawn("Syntax assets", |_| {
                Self::load();
                Ok(())
            }));
        }
    }

    pub(super) fn load() -> Self {
        Self {
            shared: ASSETS.get_or_init(|| {
                let assets = HighlightingAssets::from_binary();
                SharedAssets {
                    syntax_set: assets.get_syntax_set().expect("bat syntax assets").clone(),
                    mappings: Mutex::new(assets),
                }
            }),
        }
    }

    /// The colours of `syntax`, else bat's default theme (see [`theme`]).
    pub(super) fn theme(&self, syntax: Option<SyntaxTheme>) -> &'static Theme {
        theme(syntax)
    }

    /// Choose the syntax the way bat does for a named input: path mappings,
    /// file name and extension, then the first line, then plain text. A
    /// `language` token overrides detection, as bat's `--language` does.
    /// Colours come from `syntax` (see [`Self::theme`]).
    #[cfg(test)]
    pub(super) fn highlighter<'a>(
        &self,
        source: &'a [u8],
        path: &Path,
        language: Option<&str>,
        syntax: Option<SyntaxTheme>,
    ) -> Result<ChunkHighlighter<'a>, String> {
        self.highlighter_with_fallback(source, None, path, language, None, syntax)
    }

    /// `line_starts` is the source's line index ([`crate::resource::line_starts`])
    /// when the caller has one; otherwise it is built here.
    pub(super) fn highlighter_with_fallback<'a>(
        &self,
        source: &'a [u8],
        line_starts: Option<Arc<Vec<usize>>>,
        path: &Path,
        language: Option<&str>,
        fallback: Option<&str>,
        syntax: Option<SyntaxTheme>,
    ) -> Result<ChunkHighlighter<'a>, String> {
        let syntax_set: &'static SyntaxSet = &self.shared.syntax_set;
        let found = if let Some(language) = language {
            syntax_set.find_syntax_by_token(language)
        } else {
            let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
            let detected = self
                .shared
                .mappings
                .lock()
                .map_err(|_| "Syntax asset lookup failed".to_owned())?
                .get_syntax_for_path(&absolute, &SyntaxMapping::default())
                .map(|found| found.syntax.name.clone());
            match detected {
                Ok(name) => syntax_set.find_syntax_by_name(&name),
                Err(bat::error::Error::UndetectedSyntax(_)) => {
                    let first = source
                        .split_inclusive(|byte| *byte == b'\n')
                        .next()
                        .unwrap_or_default();
                    std::str::from_utf8(first).ok().and_then(|line| {
                        syntax_set.find_syntax_by_first_line(
                            line.strip_prefix('\u{feff}').unwrap_or(line),
                        )
                    })
                }
                Err(error) => return Err(error.to_string()),
            }
        }
        .or_else(|| fallback.and_then(|token| syntax_set.find_syntax_by_token(token)))
        .unwrap_or_else(|| syntax_set.find_syntax_plain_text());
        Ok(ChunkHighlighter::new(
            source,
            line_starts,
            syntax_set,
            found,
            self.theme(syntax),
        ))
    }
}

#[cfg(test)]
thread_local! {
    /// Test hook: make `highlight` fail for this chunk on the current thread.
    pub(super) static FAIL_AT_CHUNK: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
}

pub(super) struct ChunkHighlighter<'a> {
    source: &'a [u8],
    line_starts: Arc<Vec<usize>>,
    chunk: usize,
    syntax_set: &'a SyntaxSet,
    highlighter: Highlighter<'a>,
    theme: &'a Theme,
    plain_style: Style,
    embedded_regions: Vec<EmbeddedPlan<'a>>,
    /// `checkpoints[k]` is the state at the first line of chunk
    /// `k * stride`. The stride grows with the file so their count stays
    /// at most [`MAX_CHECKPOINTS`]: memory is bounded, and a chunk costs at
    /// most `stride - 1` extra chunks of parsing.
    checkpoints: Vec<ParserState>,
    stride: usize,
    /// Chunks parsed from the top so far.
    parsed: usize,
    /// The state at source line `.0`, where the last call stopped, so
    /// consecutive chunks never go back to a checkpoint.
    cursor: Option<(usize, ParserState)>,
    /// The state where the last approximate chunk ended, so an approximate
    /// chunk right below it continues there instead of starting afresh.
    approximate: Option<(usize, ParserState)>,
    /// Lines run through the parser so far, for tests of the checkpoints.
    parsed_lines: usize,
}

#[derive(Clone)]
struct EmbeddedPlan<'a> {
    lines: Range<usize>,
    indent: usize,
    syntax: &'a SyntaxReference,
}

#[derive(Clone)]
struct EmbeddedState {
    parse: ParseState,
    highlight: HighlightState,
}

#[derive(Clone)]
struct ParserState {
    base_parse: ParseState,
    base_highlight: HighlightState,
    region: usize,
    embedded: Option<EmbeddedState>,
}

/// Saved syntect states per file (each is a few KiB).
const MAX_CHECKPOINTS: usize = 256;

/// Lines an approximate row range parses before its first row, from a fresh
/// parser state, to settle multiline context such as an open block.
pub(super) const APPROXIMATE_CONTEXT: usize = 256;

fn leading_indent(line: &str, limit: usize) -> usize {
    line.as_bytes()
        .iter()
        .take(limit)
        .take_while(|byte| matches!(**byte, b' ' | b'\t'))
        .count()
}

impl<'a> ChunkHighlighter<'a> {
    fn new(
        source: &'a [u8],
        line_starts: Option<Arc<Vec<usize>>>,
        syntax_set: &'a SyntaxSet,
        syntax: &SyntaxReference,
        theme: &'a Theme,
    ) -> Self {
        let line_starts =
            line_starts.unwrap_or_else(|| Arc::new(crate::resource::line_starts(source)));
        let highlighter = Highlighter::new(theme);
        let plain_style = Style {
            foreground: theme.settings.foreground.unwrap_or(Color::BLACK),
            background: theme.settings.background.unwrap_or(Color::WHITE),
            font_style: FontStyle::empty(),
        };
        let start = ParserState {
            base_parse: ParseState::new(syntax),
            base_highlight: HighlightState::new(&highlighter, ScopeStack::new()),
            region: 0,
            embedded: None,
        };
        let chunk = super::CHUNK;
        let stride = line_starts
            .len()
            .div_ceil(chunk)
            .div_ceil(MAX_CHECKPOINTS)
            .max(1);
        Self {
            source,
            line_starts,
            chunk,
            syntax_set,
            highlighter,
            theme,
            plain_style,
            embedded_regions: Vec::new(),
            checkpoints: vec![start],
            stride,
            parsed: 0,
            cursor: None,
            approximate: None,
            parsed_lines: 0,
        }
    }

    /// Install immutable embedded-language regions before any chunk has been
    /// parsed. Each region uses zero-based, half-open source line numbers.
    pub(super) fn set_embedded_regions(
        &mut self,
        regions: Vec<crate::mode::EmbeddedRegion>,
    ) -> Result<(), String> {
        if self.parsed_lines != 0 || self.cursor.is_some() || self.checkpoints.len() != 1 {
            return Err("embedded regions must be set before highlighting".to_owned());
        }
        let mut plans = Vec::with_capacity(regions.len());
        let mut previous_end = 0;
        for region in regions {
            if region.lines.start >= region.lines.end
                || region.lines.end > self.line_starts.len()
                || region.lines.start < previous_end
            {
                return Err("embedded regions must be ordered, nonempty and in range".to_owned());
            }
            previous_end = region.lines.end;
            let syntax = match region.syntax {
                Some(token) => self
                    .syntax_set
                    .find_syntax_by_token(token)
                    .ok_or_else(|| format!("unknown embedded syntax {token:?}"))?,
                None => self.syntax_set.find_syntax_plain_text(),
            };
            plans.push(EmbeddedPlan {
                lines: region.lines,
                indent: region.indent,
                syntax,
            });
        }
        self.embedded_regions = plans;
        Ok(())
    }

    /// Highlights with `theme` from now on. The parse so far stands: each
    /// checkpoint keeps its parse state and scope stack, and only its
    /// highlight state is rebuilt for the new colours, so no line is parsed
    /// again.
    pub(super) fn retheme(&mut self, theme: &'a Theme) {
        self.highlighter = Highlighter::new(theme);
        self.theme = theme;
        self.plain_style = Style {
            foreground: theme.settings.foreground.unwrap_or(Color::BLACK),
            background: theme.settings.background.unwrap_or(Color::WHITE),
            font_style: FontStyle::empty(),
        };
        let highlighter = &self.highlighter;
        let rebuild = |state: &mut HighlightState| {
            *state = HighlightState::new(highlighter, state.path.clone());
        };
        for checkpoint in &mut self.checkpoints {
            rebuild(&mut checkpoint.base_highlight);
            if let Some(embedded) = &mut checkpoint.embedded {
                rebuild(&mut embedded.highlight);
            }
        }
        for (_, state) in self.cursor.iter_mut().chain(&mut self.approximate) {
            rebuild(&mut state.base_highlight);
            if let Some(embedded) = &mut state.embedded {
                rebuild(&mut embedded.highlight);
            }
        }
    }

    #[cfg(test)]
    pub(super) fn parsed_lines(&self) -> usize {
        self.parsed_lines
    }

    #[cfg(test)]
    fn with_max_checkpoints(mut self, max: usize) -> Self {
        self.stride = self.chunk_count().div_ceil(max).max(1);
        self
    }

    pub(super) fn chunk_count(&self) -> usize {
        self.line_starts.len().div_ceil(self.chunk)
    }

    /// Chunks `0..reachable()` can be highlighted now: every chunk already
    /// parsed, plus the next one after the furthest parsed line.
    pub(super) fn reachable(&self) -> usize {
        (self.parsed + 1).min(self.chunk_count().max(1))
    }

    /// Parse `rows` from `state`. Only an exact state, one reached from the
    /// top of the file, advances the parse frontier and saves checkpoints.
    fn run_rows(
        &mut self,
        rows: std::ops::Range<usize>,
        state: &mut ParserState,
        collect_regions: bool,
        exact: bool,
        mut each: impl FnMut(&str, &[(Style, &str)], bool),
    ) -> Result<(), String> {
        let has_embedded_regions = !self.embedded_regions.is_empty();
        for index in rows {
            let embedded = if has_embedded_regions {
                while self
                    .embedded_regions
                    .get(state.region)
                    .is_some_and(|region| region.lines.end <= index)
                {
                    state.region += 1;
                    state.embedded = None;
                }
                self.embedded_regions
                    .get(state.region)
                    .filter(|region| region.lines.contains(&index))
                    .cloned()
            } else {
                None
            };
            if let Some(region) = embedded.as_ref() {
                if state.embedded.is_none() {
                    state.embedded = Some(EmbeddedState {
                        parse: ParseState::new(region.syntax),
                        highlight: HighlightState::new(&self.highlighter, ScopeStack::new()),
                    });
                }
            }

            let line = self.line(index);
            let too_long = line.len() > LONG_LINE;
            let for_highlighting = if too_long { "\n" } else { &line };
            self.parsed_lines += 1;
            let ops = state
                .base_parse
                .parse_line(for_highlighting, self.syntax_set)
                .map_err(|error| error.to_string())?;
            let regions = HighlightIterator::new(
                &mut state.base_highlight,
                &ops,
                for_highlighting,
                &self.highlighter,
            );
            let mut base: Vec<(Style, &str)> = if collect_regions {
                regions.collect()
            } else {
                // Consuming the iterator retains exact highlight-stack state;
                // the unseen row needs no temporary region ownership.
                for _ in regions {}
                Vec::new()
            };
            if too_long {
                if let Some(first) = base.first_mut() {
                    first.1 = &line;
                }
            }

            if let Some(region) = embedded {
                let indent = leading_indent(&line, region.indent);
                let body = &line[indent..];
                let embedded_input = if too_long { "\n" } else { body };
                let embedded_state = state
                    .embedded
                    .as_mut()
                    .expect("active embedded region has parser state");
                let ops = embedded_state
                    .parse
                    .parse_line(embedded_input, self.syntax_set)
                    .map_err(|error| error.to_string())?;
                let inner = HighlightIterator::new(
                    &mut embedded_state.highlight,
                    &ops,
                    embedded_input,
                    &self.highlighter,
                );
                if collect_regions {
                    let mut remaining = indent;
                    let mut keep = 0;
                    while keep < base.len() && remaining > 0 {
                        let segment = base[keep].1;
                        let prefix_len = remaining.min(segment.len());
                        if !segment.is_char_boundary(prefix_len) {
                            return Err("embedded indentation splits a source character".to_owned());
                        }
                        remaining -= prefix_len;
                        if prefix_len < segment.len() {
                            base[keep].1 = &segment[..prefix_len];
                            if prefix_len > 0 {
                                keep += 1;
                            }
                            break;
                        }
                        keep += 1;
                    }
                    base.truncate(keep);
                    if too_long {
                        for _ in inner {}
                        if !body.is_empty() {
                            base.push((self.plain_style, body));
                        }
                    } else {
                        base.extend(inner);
                    }
                } else {
                    for _ in inner {}
                }
                each(&line, &base, too_long);
            } else {
                each(&line, &base, too_long);
            }
            if exact {
                self.finish_row(index, state);
            }
        }
        Ok(())
    }

    fn finish_row(&mut self, index: usize, state: &ParserState) {
        let next = index + 1;
        let complete = if next == self.line_starts.len() {
            next.div_ceil(self.chunk)
        } else {
            next / self.chunk
        };
        self.parsed = self.parsed.max(complete);
        if next.is_multiple_of(self.chunk) {
            let chunk = next / self.chunk;
            if chunk.is_multiple_of(self.stride)
                && chunk / self.stride == self.checkpoints.len()
                && chunk < self.chunk_count()
            {
                self.checkpoints.push(state.clone());
            }
        }
    }

    fn state_at(&mut self, first: usize) -> Result<ParserState, String> {
        let saved = (first / self.chunk / self.stride).min(self.checkpoints.len() - 1);
        let checkpoint = saved * self.stride * self.chunk;
        let (at, mut state) = match self.cursor.take() {
            Some((at, state)) if checkpoint <= at && at <= first => (at, state),
            _ => (checkpoint, self.checkpoints[saved].clone()),
        };
        self.run_rows(at..first, &mut state, false, true, |_, _, _| {})?;
        Ok(state)
    }

    /// Emit only the requested offsets of one chunk. Parsing stops after
    /// its last visible row, and the exact parse state survives for the next
    /// request. Earlier context is parsed only when required by the syntax.
    pub(super) fn highlight_visible(
        &mut self,
        chunk: usize,
        offsets: &[usize],
        typed: bool,
    ) -> Result<HighlightedChunk, String> {
        let first = chunk * self.chunk;
        let count = self.chunk.min(self.line_starts.len().saturating_sub(first));
        let mut output = vec![String::new(); count];
        let mut typed = typed.then(|| TypedChunkBuilder::new(count));
        let Some(&start) = offsets.first() else {
            return Ok(HighlightedChunk {
                rows: output,
                typed: typed.map(TypedChunkBuilder::finish),
            });
        };
        let end = offsets.last().copied().unwrap() + 1;
        let mut state = self.state_at(first + start)?;
        if let Some(typed) = &mut typed {
            for _ in 0..start {
                typed.skip_row();
            }
        }
        let mut wanted = offsets.iter().copied().peekable();
        let mut offset = start;
        self.run_rows(
            first + start..first + end,
            &mut state,
            true,
            true,
            |line, regions, too_long| {
                if wanted.peek() == Some(&offset) {
                    wanted.next();
                    output[offset] = bat_row(regions);
                    if let Some(typed) = &mut typed {
                        typed.push_line(line, regions, too_long);
                    }
                } else if let Some(typed) = &mut typed {
                    typed.skip_row();
                }
                offset += 1;
            },
        )?;
        self.cursor = Some((first + end, state));
        Ok(HighlightedChunk {
            rows: output,
            typed: typed.map(TypedChunkBuilder::finish),
        })
    }

    /// Every row of chunk `chunk`, without parsing the file above it. A
    /// fresh parser starts at most [`APPROXIMATE_CONTEXT`] lines earlier, at the nearest least indented
    /// line there, the place most likely to be outside any multiline
    /// construct, and a chunk right below the previous approximate one
    /// continues from where that one ended, with no fresh start. The rows
    /// can differ from exact ones, so callers replace them once the exact
    /// parse reaches them. The exact parse frontier, checkpoints and cursor
    /// are untouched.
    pub(super) fn highlight_approximate(
        &mut self,
        chunk: usize,
        typed: bool,
    ) -> Result<HighlightedChunk, String> {
        let first = chunk * self.chunk;
        let last = (first + self.chunk).min(self.line_starts.len());
        let mut state = match self.approximate.take() {
            Some((at, state)) if at == first => state,
            _ => self.approximate_start(first)?,
        };
        let rows = self.emit_chunk(first..last, &mut state, typed, false)?;
        self.approximate = Some((last, state));
        Ok(rows)
    }

    /// A fresh parser state at line `first`, settled over at most
    /// [`APPROXIMATE_CONTEXT`] lines above it.
    fn approximate_start(&mut self, first: usize) -> Result<ParserState, String> {
        let lookback = first.saturating_sub(APPROXIMATE_CONTEXT)..first;
        let sync = lookback
            .clone()
            .filter_map(|index| {
                let line = self.line(index);
                let indent = leading_indent(&line, line.len());
                (indent < line.trim_end().len()).then_some((indent, std::cmp::Reverse(index)))
            })
            .min()
            .map_or(lookback.start, |(_, index)| index.0);
        // The first checkpoint is the state at line one in the current
        // colours; the row loop finds the embedded region for `sync` itself.
        let mut state = self.checkpoints[0].clone();
        self.run_rows(sync..first, &mut state, false, false, |_, _, _| {})?;
        Ok(state)
    }

    fn line(&self, index: usize) -> std::borrow::Cow<'a, str> {
        let start = self.line_starts[index];
        let end = self
            .line_starts
            .get(index + 1)
            .copied()
            .unwrap_or(self.source.len());
        let line = String::from_utf8_lossy(&self.source[start..end]);
        if index == 0 {
            if let Some(stripped) = line.strip_prefix('\u{feff}') {
                return stripped.to_owned().into();
            }
        }
        line
    }

    /// Highlight chunk `chunk`, which must be below [`Self::reachable`]. With
    /// `rows == false` only the state advances (used to reach a far chunk of
    /// a file whose rows nobody asked for).
    pub(super) fn highlight(
        &mut self,
        chunk: usize,
        rows: bool,
        typed: bool,
    ) -> Result<Option<HighlightedChunk>, String> {
        #[cfg(test)]
        if FAIL_AT_CHUNK.with(std::cell::Cell::get) == Some(chunk) {
            return Err("injected highlight failure".to_owned());
        }
        if chunk >= self.reachable() {
            return Err(format!("syntax chunk {chunk} is not reachable yet"));
        }
        let first = chunk * self.chunk;
        let last = (first + self.chunk).min(self.line_starts.len());
        // Context-only progress continues a partially parsed chunk rather
        // than reparsing the viewport prefix it already consumed.
        let start = self
            .cursor
            .as_ref()
            .map(|(at, _)| *at)
            .filter(|at| !rows && first <= *at && *at < last)
            .unwrap_or(first);
        let mut state = self.state_at(start)?;
        let highlighted = if rows {
            Some(self.emit_chunk(start..last, &mut state, typed, true)?)
        } else {
            self.run_rows(start..last, &mut state, false, true, |_, _, _| {})?;
            None
        };
        self.cursor = Some((last, state));
        Ok(highlighted)
    }

    /// Every row of `lines`, parsed from `state`.
    fn emit_chunk(
        &mut self,
        lines: Range<usize>,
        state: &mut ParserState,
        typed: bool,
        exact: bool,
    ) -> Result<HighlightedChunk, String> {
        let mut output = Vec::with_capacity(lines.len());
        let mut typed = typed.then(|| TypedChunkBuilder::new(lines.len()));
        self.run_rows(lines, state, true, exact, |line, regions, too_long| {
            output.push(bat_row(regions));
            if let Some(typed) = &mut typed {
                typed.push_line(line, regions, too_long);
            }
        })?;
        Ok(HighlightedChunk {
            rows: output,
            typed: typed.map(TypedChunkBuilder::finish),
        })
    }
}

/// The largest source a tree-sitter view parses whole, once, for its outline
/// and colours (user decision 2026-10-18): a tree costs about 35 bytes per
/// source byte, so a 4 MiB source holds about 140 MB on the parse job until
/// its runs are made. A larger source colours from window parses only.
pub(super) const WHOLE_PARSE_BYTES: usize = 4 << 20;

pub(in crate::tui::source_view) use ts_colour::ColourRuns;

/// The one parse of a whole source in a mode that colours with tree-sitter:
/// parses `source` with `colour`'s grammar, calls `outline` (when given)
/// with the mode's symbols walked from that tree, then `runs` with the
/// colour runs of every chunk, and drops the tree. `runs` gets None when
/// the parser gives up. Polls `permit` during the parse and between chunks
/// of matcher work, and returns its error once it is cancelled or late; the
/// callbacks it has not reached are not called.
pub(super) fn parse_whole(
    colour: &'static TreeSitterColour,
    mode: &'static crate::mode::MajorMode,
    source: &[u8],
    starts: &[usize],
    outline: Option<&mut dyn FnMut(Vec<crate::source_outline::Symbol>)>,
    runs: &mut dyn FnMut(Option<ColourRuns>),
    permit: &crate::worker::WorkerPermit,
) -> Result<(), String> {
    permit.check()?;
    let language = (colour.language)();
    let mut parser = tree_sitter::Parser::new();
    let tree = if parser.set_language(&language).is_ok() {
        let mut progress = |_: &tree_sitter::ParseState| {
            if permit.cancelled() {
                std::ops::ControlFlow::Break(())
            } else {
                std::ops::ControlFlow::Continue(())
            }
        };
        let len = source.len();
        parser.parse_with_options(
            &mut |at, _| source.get(at.min(len)..).unwrap_or_default(),
            None,
            Some(tree_sitter::ParseOptions::new().progress_callback(&mut progress)),
        )
    } else {
        None
    };
    permit.check()?;
    let Some(tree) = tree else {
        if let Some(outline) = outline {
            outline(crate::source_outline::parse(mode, source));
        }
        runs(None);
        return Ok(());
    };
    if let Some(outline) = outline {
        // The outline's own grammar must be the one parsed; otherwise it
        // parses for itself.
        let shared = mode
            .symbols()
            .and_then(|symbols| symbols.language())
            .is_some_and(|outline| outline == language);
        let symbols = shared
            .then(|| crate::source_outline::parse_tree(mode, tree.root_node(), source))
            .flatten()
            .unwrap_or_else(|| crate::source_outline::parse(mode, source));
        permit.check()?;
        outline(symbols);
    }
    let built = ColourRuns::build(colour, &tree, source, starts, super::CHUNK, &mut || {
        permit.cancelled()
    });
    permit.check()?;
    runs(built);
    drop(tree);
    Ok(())
}

/// Where a tree-sitter source's exact rows come from.
enum Whole {
    /// The whole parse's runs have not landed yet: window rows stand in.
    Pending,
    Ready(Arc<ColourRuns>),
    /// No whole parse: window rows are the rows.
    Windows,
}

/// The rows of a mode that colours with tree-sitter (`Highlight::tree_sitter`),
/// with no syntect parse. Exact rows come from the colour runs of the
/// source's one whole parse ([`parse_whole`], made on the outline job and
/// handed over with [`Self::install`]); until they land, rows from a window
/// parse stand in as approximate. A source too large to parse whole, or
/// whose parse failed, takes window rows as its exact rows.
pub(super) struct TreeHighlighter<'a> {
    source: &'a [u8],
    line_starts: Arc<Vec<usize>>,
    chunk: usize,
    colourer: ts_colour::TreeColourer,
    whole: Whole,
}

impl<'a> TreeHighlighter<'a> {
    /// `whole` says whether the source's whole parse is coming.
    pub(super) fn new(
        source: &'a [u8],
        line_starts: Option<Arc<Vec<usize>>>,
        colour: &'static TreeSitterColour,
        theme: &Theme,
        faces: SyntaxFaces,
        whole: bool,
    ) -> Self {
        Self {
            source,
            line_starts: line_starts
                .unwrap_or_else(|| Arc::new(crate::resource::line_starts(source))),
            chunk: super::CHUNK,
            colourer: ts_colour::TreeColourer::new(colour, theme, faces),
            whole: if whole {
                Whole::Pending
            } else {
                Whole::Windows
            },
        }
    }

    /// The whole parse's runs, or None when it failed: window rows become
    /// the exact rows.
    pub(super) fn install(&mut self, runs: Option<Arc<ColourRuns>>) {
        self.whole = runs.map_or(Whole::Windows, Whole::Ready);
        self.colourer.release_window();
    }

    /// Whether [`Self::rows`] makes exact rows.
    pub(super) fn exact(&self) -> bool {
        !matches!(self.whole, Whole::Pending)
    }

    /// Colours from `theme` and `faces` from now on; nothing is parsed again.
    pub(super) fn retheme(&mut self, theme: &Theme, faces: SyntaxFaces) {
        self.colourer.retheme(theme, faces);
    }

    /// Every row of chunk `chunk`: exact once [`Self::exact`], else
    /// approximate from a window parse, or an error when none parses (the
    /// view waits for the exact rows). An exact chunk whose window does not
    /// parse is plain.
    pub(super) fn rows(&mut self, chunk: usize, typed: bool) -> Result<HighlightedChunk, String> {
        let first = chunk * self.chunk;
        let last = (first + self.chunk).min(self.line_starts.len());
        let mut rows = Vec::with_capacity(last.saturating_sub(first));
        let mut builder = typed.then(|| TypedChunkBuilder::new(last.saturating_sub(first)));
        let mut each = |line: &str, regions: &[(Style, &str)], too_long: bool| {
            rows.push(bat_row(regions));
            if let Some(builder) = &mut builder {
                builder.push_line(line, regions, too_long);
            }
        };
        match &self.whole {
            Whole::Ready(runs) => {
                self.colourer.whole_rows(
                    self.source,
                    &self.line_starts,
                    runs,
                    chunk,
                    first..last,
                    &mut each,
                );
            }
            Whole::Pending => {
                if !self.colourer.rows(
                    self.source,
                    &self.line_starts,
                    first..last,
                    false,
                    &mut each,
                ) {
                    return Err("no window of these rows parses".to_owned());
                }
            }
            Whole::Windows => {
                if !self.colourer.rows(
                    self.source,
                    &self.line_starts,
                    first..last,
                    false,
                    &mut each,
                ) {
                    self.colourer.plain_rows(
                        self.source,
                        &self.line_starts,
                        first..last,
                        &mut each,
                    );
                }
            }
        }
        Ok(HighlightedChunk {
            rows,
            typed: builder.map(TypedChunkBuilder::finish),
        })
    }

    /// Whether [`Self::visible_rows`] makes only the rows at `offsets` of
    /// `chunk`: rows of the first chunk, whose window starts at the top of
    /// the source. A window below the top must read to the end of the chunk
    /// (and the item it ends in) to see the errors that show it opened
    /// inside a construct, so deeper rows come a chunk at a time.
    pub(super) fn viewport_window(&self, chunk: usize) -> bool {
        chunk == 0 && !self.exact()
    }

    /// The rows at `offsets` (ascending) of chunk `chunk`, approximate from
    /// a window parse from the top of the source through the last of them
    /// (and the rest of the item it ends in); every other row is empty. A
    /// picker preview's first viewport needs no more, and the rest of the
    /// chunk follows from [`Self::rows`]. An error when no window parses,
    /// as there. Only for a chunk [`Self::viewport_window`] allows.
    pub(super) fn visible_rows(
        &mut self,
        chunk: usize,
        offsets: &[usize],
        typed: bool,
    ) -> Result<HighlightedChunk, String> {
        let first = chunk * self.chunk;
        let count = self.chunk.min(self.line_starts.len().saturating_sub(first));
        let mut rows = vec![String::new(); count];
        let mut builder = typed.then(|| TypedChunkBuilder::new(count));
        let (Some(&start), Some(&last)) = (offsets.first(), offsets.last()) else {
            return Ok(HighlightedChunk {
                rows,
                typed: builder.map(TypedChunkBuilder::finish),
            });
        };
        let end = (last + 1).min(count);
        if let Some(builder) = &mut builder {
            for _ in 0..start {
                builder.skip_row();
            }
        }
        let mut wanted = offsets.iter().copied().peekable();
        let mut offset = start;
        let mut each = |line: &str, regions: &[(Style, &str)], too_long: bool| {
            if wanted.peek() == Some(&offset) {
                wanted.next();
                rows[offset] = bat_row(regions);
                if let Some(builder) = &mut builder {
                    builder.push_line(line, regions, too_long);
                }
            } else if let Some(builder) = &mut builder {
                builder.skip_row();
            }
            offset += 1;
        };
        if start < end
            && !self.colourer.rows(
                self.source,
                &self.line_starts,
                first + start..first + end,
                true,
                &mut each,
            )
        {
            return Err("no window of these rows parses".to_owned());
        }
        Ok(HighlightedChunk {
            rows,
            typed: builder.map(TypedChunkBuilder::finish),
        })
    }

    #[cfg(test)]
    pub(super) fn window_parses(&self) -> usize {
        self.colourer.parses
    }

    /// The line after the last window parse's lines.
    #[cfg(test)]
    pub(super) fn window_end(&self) -> usize {
        self.colourer.window_end()
    }
}

/// bat's terminal color for a theme color (true color output).
fn write_color(output: &mut String, color: Color) -> bool {
    match color.a {
        0 => match color.r {
            0..=7 => {
                let _ = write!(output, "{}", 30 + color.r);
            }
            n => {
                let _ = write!(output, "38;5;{n}");
            }
        },
        1 => return false,
        _ => {
            let _ = write!(output, "38;2;{};{};{}", color.r, color.g, color.b);
        }
    }
    true
}

/// One display row exactly as bat prints a line without wrapping or
/// decorations: each region painted with its style and reset, line endings
/// dropped.
fn bat_row(regions: &[(Style, &str)]) -> String {
    let mut row = String::new();
    for (style, text) in regions {
        let trimmed = text.trim_end_matches(['\r', '\n']);
        if !trimmed.is_empty() {
            let bold = style.font_style.contains(FontStyle::BOLD);
            let underline = style.font_style.contains(FontStyle::UNDERLINE);
            let mut codes = String::new();
            if bold {
                codes.push('1');
            }
            if underline {
                if !codes.is_empty() {
                    codes.push(';');
                }
                codes.push('4');
            }
            let mark = codes.len();
            if !codes.is_empty() {
                codes.push(';');
            }
            if !write_color(&mut codes, style.foreground) {
                codes.truncate(mark);
            }
            if codes.is_empty() {
                row.push_str(trimmed);
            } else {
                row.push_str("\x1b[");
                row.push_str(&codes);
                row.push('m');
                row.push_str(trimmed);
                row.push_str("\x1b[0m");
            }
        }
        row.push_str(&text[trimmed.len()..]);
    }
    let end = row.trim_end_matches(['\r', '\n']).len();
    row.truncate(end);
    row
}

#[cfg(test)]
pub(super) fn highlight_lines(
    source: &[u8],
    path: &Path,
    first: usize,
    last: usize,
    typed: bool,
) -> Option<HighlightedChunk> {
    let assets = Assets::load();
    let mut highlighter = assets.highlighter(source, path, None, None).ok()?;
    let mut rows = Vec::new();
    let mut typed_chunks = Vec::new();
    for chunk in 0..highlighter.chunk_count() {
        let result = highlighter.highlight(chunk, true, typed).ok()??;
        rows.extend(result.rows);
        typed_chunks.extend(result.typed);
    }
    let rows = rows.get(first - 1..last)?.to_vec();
    let typed = typed_chunks
        .into_iter()
        .nth((first - 1) / super::CHUNK)
        .filter(|_| (first - 1) / super::CHUNK == (last - 1) / super::CHUNK);
    Some(HighlightedChunk { rows, typed })
}

mod ts_colour;
#[cfg(test)]
mod ts_colour_spike;

/// Rust whose line 2,500 opens a block comment that closes on line
/// 2,830, inside chunk 22 (lines 2,816 to 2,943): a parse that starts
/// within 256 lines of the chunk starts inside the comment.
#[cfg(test)]
pub(super) fn comment_closing_in_chunk() -> String {
    (0..3000)
        .map(|i| match i {
            2500 => "/*\n".to_owned(),
            2830 => "*/\n".to_owned(),
            _ => format!("fn f{i}() {{}}\n"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_mode_syntax_tokens_exist_in_the_shipped_assets() {
        let assets = Assets::load();
        for mode in crate::mode::commands() {
            if let Some(token) = mode.highlight().syntax() {
                assert!(
                    assets
                        .shared
                        .syntax_set
                        .find_syntax_by_token(token)
                        .is_some(),
                    "{} requests unavailable syntax {token}",
                    mode.name
                        .render(crate::command_name::NameDisplay::Qualified)
                );
            }
        }
    }

    #[test]
    fn content_selected_mode_owns_syntax_even_with_a_conflicting_filename() {
        let source = b"# -*- python -*-\ndef answer():\n    return True\n";
        let assets = Assets::load();
        let reference = assets
            .highlighter(source, Path::new("reference.py"), Some("Python"), None)
            .unwrap()
            .highlight(0, true, false)
            .unwrap()
            .unwrap()
            .rows;
        for path in [Path::new("script.rs"), Path::new("script")] {
            let mode = crate::mode::mode_for_content(path, source);
            assert_eq!(mode, &crate::mode::PYTHON_MODE);
            let actual = assets
                .highlighter(source, path, mode.highlight().syntax(), None)
                .unwrap()
                .highlight(0, true, false)
                .unwrap()
                .unwrap()
                .rows;
            assert_eq!(actual, reference);
        }
        let filename_only = assets
            .highlighter(source, Path::new("script.rs"), None, None)
            .unwrap()
            .highlight(0, true, false)
            .unwrap()
            .unwrap()
            .rows;
        assert_ne!(
            reference, filename_only,
            "fixture distinguishes Python from filename-selected Rust"
        );
    }

    #[test]
    fn generic_config_fallback_colors_tokens_and_preserves_exact_preview_text() {
        let source = b"# a comment\nname = \"quoted value\"\ncount = 42\n";
        let path = Path::new("ordinary.conf");
        let assets = Assets::load();
        let mode = crate::mode::mode_for(path);
        let mut highlighter = assets
            .highlighter_with_fallback(
                source,
                None,
                path,
                mode.highlight().syntax(),
                mode.highlight().fallback_syntax(),
                None,
            )
            .unwrap();
        let chunk = highlighter.highlight(0, true, true).unwrap().unwrap();
        let rows: Vec<_> = chunk
            .rows
            .iter()
            .map(|row| ov_text::strip_ansi(row))
            .collect();
        assert_eq!(
            rows,
            ["# a comment", "name = \"quoted value\"", "count = 42"]
        );
        assert!(
            chunk.typed.as_ref().unwrap().row(1).unwrap().runs.len() > 1,
            "quoted values have a distinct token style"
        );
        let excerpt = highlight_excerpt(
            "name = \"quoted value\"",
            path,
            None,
            &crate::worker::WorkerPermit::for_test(),
        )
        .unwrap();
        assert_eq!(ov_text::strip_ansi(&excerpt), "name = \"quoted value\"");
        assert_eq!(excerpt, chunk.rows[1]);
    }

    #[test]
    fn config_fallback_preserves_existing_specialized_grammars() {
        let assets = Assets::load();
        for (name, text) in [
            ("example.ini", "[section]\nkey = value\n"),
            ("example.properties", "key = value\n"),
            ("example.service", "[Service]\nExecStart=/bin/true\n"),
            ("nginx.conf", "server {\n    listen 80;\n}\n"),
            (
                "/etc/nginx/sites-enabled/test.conf",
                "server { listen 80; }\n",
            ),
            (".gitconfig", "[core]\n    editor = emacs\n"),
            (".env", "TOKEN=\"quoted value\"\n"),
        ] {
            let path = Path::new(name);
            let expected = assets
                .highlighter(text.as_bytes(), path, None, None)
                .unwrap()
                .highlight(0, true, false)
                .unwrap()
                .unwrap()
                .rows;
            let actual = assets
                .highlighter_with_fallback(text.as_bytes(), None, path, None, Some("Conf"), None)
                .unwrap()
                .highlight(0, true, false)
                .unwrap()
                .unwrap()
                .rows;
            assert_eq!(actual, expected, "{name}");
        }
    }
    use bat::{Input, PrettyPrinter};

    #[test]
    fn normalized_excerpt_text_falls_back_without_shifting_match_offsets() {
        let text = "\u{feff}fn matched() {}";
        let styled = highlight_excerpt(
            text,
            Path::new("example.rs"),
            None,
            &crate::worker::WorkerPermit::for_test(),
        );
        assert!(styled
            .as_ref()
            .is_none_or(|value| ov_text::strip_ansi(value) == text));
    }

    #[test]
    fn bounded_excerpts_keep_text_and_use_the_requested_syntax_theme() {
        let source = "let needle = 123;";
        let path = Path::new("source.rs");
        let permit = crate::worker::WorkerPermit::for_test();
        let default = highlight_excerpt(source, path, None, &permit).unwrap();
        let (themes, problems) =
            crate::tui::faces::parse_faces_file("[themes.nord]\nsyntax-theme = \"Nord\"\n");
        assert!(problems.is_empty());
        let nord = highlight_excerpt(
            source,
            path,
            themes.themes["nord"].settings.syntax_theme,
            &permit,
        )
        .unwrap();
        assert_eq!(ov_text::strip_ansi(&default), source);
        assert_eq!(ov_text::strip_ansi(&nord), source);
        assert_ne!(default, nord);
        assert!(highlight_excerpt(&"x".repeat(1025), path, None, &permit).is_none());
        assert!(highlight_excerpt("first\nsecond", path, None, &permit).is_none());
    }

    fn bat_rows(source: &[u8], path: &Path) -> Vec<String> {
        let mut printer = PrettyPrinter::new();
        printer
            .line_numbers(false)
            .grid(false)
            .header(false)
            .snip(false)
            .input(Input::from_bytes(source).name(path))
            .term_width(100);
        let mut rendered = String::new();
        printer.print_with_writer(Some(&mut rendered)).unwrap();
        rendered
            .lines()
            .map(|line| line.trim_end_matches('\r').to_owned())
            .collect()
    }

    fn chunked_rows(source: &[u8], path: &Path, order: &[usize]) -> Vec<String> {
        let assets = Assets::load();
        let mut highlighter = assets.highlighter(source, path, None, None).unwrap();
        let count = highlighter.chunk_count();
        let mut chunks = vec![None; count];
        for &chunk in order.iter().filter(|chunk| **chunk < count) {
            while highlighter.reachable() <= chunk {
                let next = highlighter.reachable() - 1;
                highlighter.highlight(next, false, false).unwrap();
            }
            chunks[chunk] = Some(
                highlighter
                    .highlight(chunk, true, false)
                    .unwrap()
                    .unwrap()
                    .rows,
            );
        }
        for (chunk, rows) in chunks.iter_mut().enumerate() {
            if rows.is_none() {
                *rows = Some(
                    highlighter
                        .highlight(chunk, true, false)
                        .unwrap()
                        .unwrap()
                        .rows,
                );
            }
        }
        chunks.into_iter().flatten().flatten().collect()
    }

    fn embedded_chunked_rows(
        source: &[u8],
        path: &Path,
        regions: Vec<crate::mode::EmbeddedRegion>,
        order: &[usize],
    ) -> Vec<String> {
        let assets = Assets::load();
        let mut highlighter = assets.highlighter(source, path, None, None).unwrap();
        highlighter.set_embedded_regions(regions).unwrap();
        let mut chunks = vec![None; highlighter.chunk_count()];
        let count = chunks.len();
        for &chunk in order.iter().filter(|chunk| **chunk < count) {
            while highlighter.reachable() <= chunk {
                let next = highlighter.reachable() - 1;
                highlighter.highlight(next, false, false).unwrap();
            }
            chunks[chunk] = Some(
                highlighter
                    .highlight(chunk, true, false)
                    .unwrap()
                    .unwrap()
                    .rows,
            );
        }
        for (chunk, rows) in chunks.iter_mut().enumerate() {
            if rows.is_none() {
                *rows = Some(
                    highlighter
                        .highlight(chunk, true, false)
                        .unwrap()
                        .unwrap()
                        .rows,
                );
            }
        }
        chunks.into_iter().flatten().flatten().collect()
    }

    #[test]
    #[ignore = "manual cold source context attribution"]
    fn source_context_profile() {
        use std::hash::{Hash, Hasher};
        let path = std::env::var("OV_CONTEXT_FILE").expect("OV_CONTEXT_FILE fixture");
        let source = std::fs::read(&path).unwrap();
        let total = source.split_inclusive(|byte| *byte == b'\n').count();
        let target = total * 2 / 3;
        let chunk = target / super::super::CHUNK;
        let start = target % super::super::CHUNK;
        let offsets: Vec<_> = (start..(start + 30).min(super::super::CHUNK)).collect();
        let assets = Assets::load();
        for round in 1..=3 {
            let wall = std::time::Instant::now();
            let cpu = crate::alloc_count::thread_cpu_time();
            let ((highlighted, parsed), allocations) =
                crate::alloc_count::count_allocations(|| {
                    let mut highlighter = assets
                        .highlighter(&source, Path::new(&path), None, None)
                        .unwrap();
                    let rows = highlighter
                        .highlight_visible(chunk, &offsets, true)
                        .unwrap();
                    (rows, highlighter.parsed_lines)
                });
            let cpu = crate::alloc_count::thread_cpu_time() - cpu;
            let elapsed = wall.elapsed();
            let mut hash = std::collections::hash_map::DefaultHasher::new();
            highlighted.rows.hash(&mut hash);
            println!("context bytes={} lines={total} target={} round={round} parsed={parsed} allocations={allocations} wall_us={} cpu_us={} hash={:x}",source.len(),target+1,elapsed.as_micros(),cpu.as_micros(),hash.finish());
        }
    }

    #[test]
    fn context_advancement_does_not_collect_discarded_row_regions() {
        let assets = Assets::load();
        for (path, text) in [
            ("x.txt", "ordinary contents\n"),
            ("x.rs", "let value = 42;\n"),
        ] {
            for count in [32, 64] {
                let source = text.repeat(count + 2);
                let mut counts = [0; 2];
                for (index, collect) in [false, true].into_iter().enumerate() {
                    let mut highlighter = assets
                        .highlighter(source.as_bytes(), Path::new(path), None, None)
                        .unwrap();
                    // Keep checkpoint cloning outside this per-line work count.
                    highlighter.chunk = count + 3;
                    let mut state = highlighter.state_at(0).unwrap();
                    highlighter
                        .run_rows(0..1, &mut state, collect, true, |_, _, _| {})
                        .unwrap();
                    let mut visited = 0;
                    let ((), allocations) = crate::alloc_count::count_allocations(|| {
                        highlighter
                            .run_rows(
                                1..count + 1,
                                &mut state,
                                collect,
                                true,
                                |line, regions, _| {
                                    assert_eq!(line, text);
                                    assert_eq!(regions.is_empty(), !collect);
                                    visited += 1;
                                },
                            )
                            .unwrap();
                    });
                    assert_eq!(visited, count);
                    counts[index] = allocations;
                }
                assert!(
                    counts[1] >= counts[0] + count as u64,
                    "{path}: omitted/collected {:?} for {count} lines",
                    counts
                );
                if path == "x.txt" {
                    // Syntect still makes five parser-operation allocations per
                    // plain row. This ceiling excludes the removed region
                    // owner.
                    assert!(
                        counts[0] <= 5 * count as u64,
                        "legacy plain parser debt: {:?}",
                        counts
                    );
                }
            }
        }
    }

    #[test]
    fn partial_context_progress_uses_the_nearest_saved_state() {
        let source: String = (0..1200).map(|i| format!("fn f{i}() {{}}\n")).collect();
        let assets = Assets::load();
        let mut highlighter = assets
            .highlighter(source.as_bytes(), Path::new("x.rs"), None, None)
            .unwrap();
        highlighter.highlight_visible(0, &[0, 1, 2], true).unwrap();
        highlighter.highlight(0, false, false).unwrap();
        assert_eq!(highlighter.parsed_lines, super::super::CHUNK);
        highlighter.highlight_visible(1, &[2, 3], true).unwrap();
        assert_eq!(highlighter.parsed_lines, super::super::CHUNK + 4);
        for chunk in 1..7 {
            highlighter.highlight(chunk, false, false).unwrap();
        }
        highlighter.highlight_visible(0, &[0, 1], true).unwrap();
        let before = highlighter.parsed_lines;
        highlighter.highlight(6, true, true).unwrap();
        assert_eq!(
            highlighter.parsed_lines - before,
            super::super::CHUNK,
            "an earlier cursor must not bypass a closer checkpoint"
        );
    }

    #[test]
    fn source_workers_share_assets_but_keep_independent_parser_state() {
        let assets = Assets::load();
        let identity = assets.shared as *const SharedAssets as usize;
        let worker = std::thread::spawn(|| Assets::load().shared as *const SharedAssets as usize);
        assert_eq!(worker.join().unwrap(), identity);
        let path = Path::new("x.rs");
        let mut comment = assets
            .highlighter(b"/* open\nstill comment\n", path, None, None)
            .unwrap();
        comment.highlight_visible(0, &[0, 1], true).unwrap();
        let source = b"fn fresh() {}\n";
        let mut fresh = assets.highlighter(source, path, None, None).unwrap();
        let row = fresh.highlight_visible(0, &[0], true).unwrap();
        assert_eq!(row.rows[0], bat_rows(source, path)[0]);
    }

    #[test]
    fn viewport_rows_stop_at_the_last_visible_line_and_keep_syntax_context() {
        let source: String = (0..400)
            .map(|i| match i % 7 {
                0 => "/* comment\n".to_owned(),
                1 => "still comment */\n".to_owned(),
                _ => format!("let v{i} = \"{i}\";\n"),
            })
            .collect();
        let assets = Assets::load();
        let path = Path::new("viewport.rs");
        let expected = bat_rows(source.as_bytes(), path);
        let mut highlighter = assets
            .highlighter(source.as_bytes(), path, None, None)
            .unwrap();
        for offsets in [vec![0, 1, 2, 3, 4], vec![5, 6, 7, 8], vec![12, 13, 20]] {
            let result = highlighter.highlight_visible(0, &offsets, true).unwrap();
            assert_eq!(highlighter.parsed_lines, offsets.last().unwrap() + 1);
            let typed = result.typed.unwrap();
            for (offset, row) in result.rows.iter().enumerate() {
                if offsets.contains(&offset) {
                    assert_eq!(row, &expected[offset]);
                    assert!(typed.row(offset).is_some());
                } else {
                    assert!(row.is_empty(), "offscreen row {offset} was emitted");
                    assert!(typed.row(offset).is_none());
                }
            }
        }
        let full = highlighter.highlight(0, true, true).unwrap().unwrap();
        assert_eq!(full.rows, expected[..super::super::CHUNK]);
        let earlier = highlighter.highlight_visible(0, &[2, 3], true).unwrap();
        assert_eq!(earlier.rows[2], expected[2]);
        assert_eq!(earlier.rows[3], expected[3]);
    }

    #[test]
    fn chunked_rows_match_bat_in_any_request_order() {
        use crate::test_fixtures::fixture;
        // Embedded, so the test does not read the checkout it was built in.
        let mut cases: Vec<(std::path::PathBuf, Vec<u8>)> = [
            fixture!("src/tui/source_view.rs"),
            fixture!("src/source_outline/elisp.rs"),
            fixture!("Cargo.toml"),
            fixture!("README.md"),
            fixture!("tests/corpus/agents-guide.md"),
        ]
        .iter()
        .map(|(name, source)| (name.into(), source.to_vec()))
        .collect();
        cases.push((
            "x.py".into(),
            b"#!/usr/bin/env python3\nclass A:\n    '''doc\n    string'''\n    def f(self):\n        return 1\n"
                .to_vec(),
        ));
        cases.push((
            "noext".into(),
            b"#!/bin/sh\necho \"hi\" # comment\n".to_vec(),
        ));
        cases.push((
            "x.go".into(),
            b"package main\n\n/* open\ncomment */\nfunc (a A) String() string {\n\treturn \"a\"\r\n}".to_vec(),
        ));
        cases.push(("long.rs".into(), {
            let mut long = b"// long\nlet s = \"".to_vec();
            long.extend(std::iter::repeat_n(b'x', LONG_LINE + 10));
            long.extend_from_slice(b"\";\nfn after() {}\n");
            long
        }));
        cases.push((
            "bom.rs".into(),
            "\u{feff}fn main() {}\n".as_bytes().to_vec(),
        ));
        for (path, source) in cases {
            let expected = bat_rows(&source, &path);
            assert_eq!(
                chunked_rows(&source, &path, &[]),
                expected,
                "{}",
                path.display()
            );
            assert_eq!(
                chunked_rows(&source, &path, &[9, 3, 0, 20, 1]),
                expected,
                "{}",
                path.display()
            );
        }
    }

    #[test]
    fn embedded_shell_regions_keep_yaml_and_source_text_intact() {
        let source =
            b"run: |\n  # shell comment\n  echo \"$HOME\"\n  printf '%s\\n' done\nafter: true\n";
        let path = Path::new("block.yaml");
        let expected = bat_rows(source, path);
        let embedded = embedded_chunked_rows(
            source,
            path,
            vec![crate::mode::EmbeddedRegion {
                lines: 1..4,
                indent: 2,
                syntax: Some("sh"),
            }],
            &[],
        );
        assert_eq!(embedded.len(), expected.len());
        assert_eq!(embedded[0], expected[0], "the YAML header keeps its style");
        assert_eq!(embedded[4], expected[4], "the YAML body resumes afterward");
        assert_eq!(
            embedded
                .iter()
                .map(|row| ov_text::strip_ansi(row))
                .collect::<Vec<_>>(),
            expected
                .iter()
                .map(|row| ov_text::strip_ansi(row))
                .collect::<Vec<_>>(),
            "syntax composition preserves every source byte"
        );
        assert_ne!(
            embedded[1], expected[1],
            "shell comments replace scalar color"
        );
        assert_ne!(
            embedded[2], expected[2],
            "shell syntax applies to each body row"
        );
        assert_eq!(embedded[4], expected[4], "the adjacent scalar stays YAML");

        let assets = Assets::load();
        let mut typed = assets.highlighter(source, path, None, None).unwrap();
        typed
            .set_embedded_regions(vec![crate::mode::EmbeddedRegion {
                lines: 1..4,
                indent: 2,
                syntax: Some("sh"),
            }])
            .unwrap();
        let typed = typed
            .highlight_visible(0, &[1, 2, 3], true)
            .unwrap()
            .typed
            .unwrap();
        assert!(!typed.row(1).unwrap().runs.is_empty());
        assert!(!typed.row(2).unwrap().runs.is_empty());
        assert!(!typed.row(3).unwrap().runs.is_empty());
    }

    #[test]
    fn embedded_state_survives_chunk_boundaries_and_out_of_order_requests() {
        let mut source = String::new();
        for index in 0..super::super::CHUNK - 2 {
            writeln!(source, "before_{index}: value").unwrap();
        }
        source.push_str("run: |\n  # shell comment\n  cat <<'EOF'\n  body\n  EOF\nafter: true\n");
        let path = Path::new("block.yaml");
        let first = super::super::CHUNK - 1;
        let regions = vec![crate::mode::EmbeddedRegion {
            lines: first..first + 4,
            indent: 2,
            syntax: Some("sh"),
        }];
        let ordered = embedded_chunked_rows(source.as_bytes(), path, regions.clone(), &[]);
        let sparse = embedded_chunked_rows(source.as_bytes(), path, regions, &[3, 1, 0, 2]);
        assert_eq!(sparse, ordered);
        let base = bat_rows(source.as_bytes(), path);
        assert_eq!(ordered[first - 1], base[first - 1]);
        assert_eq!(ordered[first + 4], base[first + 4]);
        assert_ne!(ordered[first], base[first]);
    }

    #[test]
    fn embedded_sparse_checkpoints_survive_retheme_and_far_first_access() {
        let source = format!(
            "run: |\n{}",
            (0..super::super::CHUNK * 24)
                .map(|line| format!("  # shell comment {line}\n"))
                .collect::<String>()
        );
        let path = Path::new("block.yaml");
        let region = crate::mode::EmbeddedRegion {
            lines: 1..super::super::CHUNK * 24 + 1,
            indent: 2,
            syntax: Some("sh"),
        };
        let assets = Assets::load();
        let (themes, problems) =
            crate::tui::faces::parse_faces_file("[themes.nord]\nsyntax-theme = \"Nord\"\n");
        assert!(problems.is_empty());
        let nord = themes.themes["nord"].settings.syntax_theme;
        let theme_assets = Assets::load();

        let mut dense = assets
            .highlighter(source.as_bytes(), path, None, None)
            .unwrap();
        dense.set_embedded_regions(vec![region.clone()]).unwrap();
        dense.retheme(theme_assets.theme(nord));
        let expected: Vec<_> = (0..dense.chunk_count())
            .map(|chunk| dense.highlight(chunk, true, false).unwrap().unwrap().rows)
            .collect();

        let mut sparse = assets
            .highlighter(source.as_bytes(), path, None, None)
            .unwrap()
            .with_max_checkpoints(4);
        sparse.set_embedded_regions(vec![region]).unwrap();
        while sparse.reachable() <= 20 {
            let next = sparse.reachable() - 1;
            sparse.highlight(next, false, false).unwrap();
        }
        sparse.retheme(theme_assets.theme(nord));
        for chunk in [20, 1, 17, 0, 23, 4] {
            while sparse.reachable() <= chunk {
                let next = sparse.reachable() - 1;
                sparse.highlight(next, false, false).unwrap();
            }
            let rows = sparse.highlight(chunk, true, false).unwrap().unwrap().rows;
            assert_eq!(rows, expected[chunk], "chunk {chunk}");
        }
        assert!(sparse.checkpoints.len() <= 4);
    }

    #[test]
    fn embedded_unknown_syntax_uses_plain_body_style() {
        let source = b"run: |\n  ambiguous words\nafter: true\n";
        let path = Path::new("block.yaml");
        let base = bat_rows(source, path);
        let plain = embedded_chunked_rows(
            source,
            path,
            vec![crate::mode::EmbeddedRegion {
                lines: 1..2,
                indent: 2,
                syntax: None,
            }],
            &[],
        );
        assert_eq!(
            ov_text::strip_ansi(&plain[1]),
            ov_text::strip_ansi(&base[1])
        );
        assert_ne!(
            plain[1], base[1],
            "unknown scalar bodies are not YAML strings"
        );
    }

    #[test]
    fn embedded_python_preserves_tabs_unicode_and_crlf() {
        let source = "code: |\r\n\tprint(\"café\")\r\n\tvalue = 2\r\nafter: yes\r\n";
        let path = Path::new("block.yaml");
        let rows = embedded_chunked_rows(
            source.as_bytes(),
            path,
            vec![crate::mode::EmbeddedRegion {
                lines: 1..3,
                indent: 1,
                syntax: Some("python"),
            }],
            &[],
        );
        assert_eq!(
            rows.iter()
                .map(|row| ov_text::strip_ansi(row))
                .collect::<Vec<_>>(),
            bat_rows(source.as_bytes(), path)
                .iter()
                .map(|row| ov_text::strip_ansi(row))
                .collect::<Vec<_>>()
        );
        assert_ne!(rows[1], rows[2]);
    }

    #[test]
    fn embedded_chunk_styling_has_a_bounded_allocation_delta() {
        const REGION_ROWS: usize = 6;
        let source = b"run: |\n  echo first\n  echo second\n  echo third\n  echo fourth\n  echo fifth\n  echo sixth\nafter: true\n";
        let path = Path::new("block.yaml");
        let assets = Assets::load();
        let mut ordinary = assets.highlighter(source, path, None, None).unwrap();
        let mut embedded = assets.highlighter(source, path, None, None).unwrap();
        let shell_source =
            b"echo first\necho second\necho third\necho fourth\necho fifth\necho sixth\n";
        let mut standalone = assets
            .highlighter(shell_source, Path::new("body.sh"), Some("sh"), None)
            .unwrap();
        embedded
            .set_embedded_regions(vec![crate::mode::EmbeddedRegion {
                lines: 1..1 + REGION_ROWS,
                indent: 2,
                syntax: Some("sh"),
            }])
            .unwrap();

        // The syntax parsers compile their regular expressions lazily on the
        // first pass. Warm the actual YAML and embedded-language paths before
        // measuring repeated chunk rebuilds from their initial checkpoints.
        ordinary.highlight(0, true, false).unwrap();
        embedded.highlight(0, true, false).unwrap();
        standalone.highlight(0, true, false).unwrap();

        let (_, ordinary_allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..3 {
                ordinary.highlight(0, true, false).unwrap();
            }
        });
        let (_, embedded_allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..3 {
                embedded.highlight(0, true, false).unwrap();
            }
        });
        let (_, standalone_allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..3 {
                standalone.highlight(0, true, false).unwrap();
            }
        });
        assert!(
            embedded_allocations
                <= ordinary_allocations + standalone_allocations + (REGION_ROWS * 2 * 3) as u64,
            "composed allocations {embedded_allocations}; ordinary YAML {ordinary_allocations}; standalone shell {standalone_allocations}"
        );
    }

    #[test]
    fn earlier_chunks_restart_from_checkpoints_without_reparsing() {
        let source: String = (0..1200)
            .map(|i| format!("let v{i} = \"{i}\";\n"))
            .collect();
        let assets = Assets::load();
        let mut highlighter = assets
            .highlighter(source.as_bytes(), Path::new("x.rs"), None, None)
            .unwrap();
        while highlighter.reachable() <= 8 {
            let next = highlighter.reachable() - 1;
            assert!(highlighter.highlight(next, false, false).unwrap().is_none());
        }
        assert_eq!(highlighter.parsed_lines, 8 * super::super::CHUNK);
        let late = highlighter.highlight(8, true, true).unwrap().unwrap();
        let early = highlighter.highlight(2, true, true).unwrap().unwrap();
        assert_eq!(highlighter.parsed_lines, 10 * super::super::CHUNK);
        assert!(ov_text::strip_ansi(&late.rows[0]).starts_with("let v1024 "));
        assert!(ov_text::strip_ansi(&early.rows[0]).starts_with("let v256 "));
        assert!(late.typed.unwrap().row(0).is_some());
    }

    #[test]
    fn approximate_rows_leave_the_exact_parse_untouched() {
        let source: String = (0..1200)
            .map(|i| format!("let v{i} = \"{i}\";\n"))
            .collect();
        let assets = Assets::load();
        let mut highlighter = assets
            .highlighter(source.as_bytes(), Path::new("x.rs"), None, None)
            .unwrap();
        let approximate = highlighter.highlight_approximate(8, true).unwrap();
        assert_eq!(highlighter.reachable(), 1);
        assert_eq!(highlighter.checkpoints.len(), 1);
        assert!(highlighter.cursor.is_none());
        assert!(highlighter.parsed_lines <= APPROXIMATE_CONTEXT + super::super::CHUNK);
        while highlighter.reachable() <= 8 {
            let next = highlighter.reachable() - 1;
            highlighter.highlight(next, false, false).unwrap();
        }
        let exact = highlighter.highlight(8, true, true).unwrap().unwrap();
        // Context-free lines come out the same either way.
        assert_eq!(approximate.rows, exact.rows);
        assert!(approximate.typed.unwrap().row(3).is_some());
    }

    #[test]
    fn adjacent_approximate_chunks_continue_without_a_fresh_start() {
        let source: String = (0..1200)
            .map(|i| format!("let v{i} = \"{i}\";\n"))
            .collect();
        let assets = Assets::load();
        let mut highlighter = assets
            .highlighter(source.as_bytes(), Path::new("x.rs"), None, None)
            .unwrap();
        highlighter.highlight_approximate(6, false).unwrap();
        let after_first = highlighter.parsed_lines;
        let below = highlighter.highlight_approximate(7, false).unwrap();
        assert_eq!(highlighter.parsed_lines - after_first, super::super::CHUNK);
        assert!(ov_text::strip_ansi(&below.rows[0]).starts_with("let v896 "));
        // A chunk that does not adjoin the last one starts afresh.
        let before_far = highlighter.parsed_lines;
        highlighter.highlight_approximate(5, false).unwrap();
        assert!(highlighter.parsed_lines - before_far > super::super::CHUNK);
        assert!(highlighter.cursor.is_none());
    }

    #[test]
    fn sparse_checkpoints_stay_bounded_and_keep_rows_exact() {
        let source: String = (0..3000)
            .map(|i| {
                if i % 7 == 0 {
                    "/* a comment\n".to_owned()
                } else if i % 7 == 1 {
                    "   still comment */\n".to_owned()
                } else {
                    format!("let v{i} = \"{i}\";\n")
                }
            })
            .collect();
        let path = Path::new("x.rs");
        let assets = Assets::load();
        let mut dense = assets
            .highlighter(source.as_bytes(), path, None, None)
            .unwrap();
        let count = dense.chunk_count();
        let expected: Vec<_> = (0..count)
            .map(|chunk| dense.highlight(chunk, true, false).unwrap().unwrap().rows)
            .collect();
        let mut sparse = assets
            .highlighter(source.as_bytes(), path, None, None)
            .unwrap()
            .with_max_checkpoints(4);
        for chunk in [20, 3, 17, 0, 23, 11, 12, 5] {
            while sparse.reachable() <= chunk {
                let next = sparse.reachable() - 1;
                sparse.highlight(next, false, false).unwrap();
            }
            let rows = sparse.highlight(chunk, true, false).unwrap().unwrap().rows;
            assert_eq!(rows, expected[chunk], "chunk {chunk}");
        }
        assert!(
            sparse.checkpoints.len() <= 4,
            "{}",
            sparse.checkpoints.len()
        );
        assert!(count.div_ceil(MAX_CHECKPOINTS) >= 1);
    }

    #[test]
    fn mjs_uses_the_typescript_grammar() {
        let source = b"export const x = 1;\nfunction hello(name) { return `Hi ${name}`; }\n";
        let assets = Assets::load();
        let mut highlighter = assets
            .highlighter(source, Path::new("x.mjs"), Some("TypeScript"), None)
            .unwrap();
        let rows = highlighter.highlight(0, true, false).unwrap().unwrap().rows;
        assert!(rows[0].contains("\x1b["));
        assert!(ov_text::strip_ansi(&rows[1]).contains("hello"));
    }

    /// Tree-sitter rows for `source` in `path`'s mode, in the default
    /// colours; `whole` says whether a whole parse's runs are coming.
    fn tree_highlighter<'a>(source: &'a [u8], path: &Path, whole: bool) -> TreeHighlighter<'a> {
        TreeHighlighter::new(
            source,
            None,
            crate::mode::mode_for(path)
                .highlight()
                .tree_sitter()
                .unwrap(),
            Assets::load().theme(None),
            SyntaxFaces::default(),
            whole,
        )
    }

    /// The colour runs of `source`'s whole parse in `path`'s mode.
    fn whole_runs(source: &[u8], path: &Path) -> Arc<ColourRuns> {
        let mode = crate::mode::mode_for(path);
        let starts = crate::resource::line_starts(source);
        let mut runs = None;
        parse_whole(
            mode.highlight().tree_sitter().unwrap(),
            mode,
            source,
            &starts,
            None,
            &mut |built| runs = built,
            &crate::worker::WorkerPermit::for_test(),
        )
        .unwrap();
        Arc::new(runs.expect("the source parses"))
    }

    fn exact_chunk(assets: &Assets, source: &[u8], path: &Path, chunk: usize) -> Vec<String> {
        let mut highlighter = assets.highlighter(source, path, None, None).unwrap();
        while highlighter.reachable() <= chunk {
            let next = highlighter.reachable() - 1;
            highlighter.highlight(next, false, false).unwrap();
        }
        highlighter
            .highlight(chunk, true, false)
            .unwrap()
            .unwrap()
            .rows
    }

    #[test]
    fn viewport_rows_parse_only_through_the_viewport_and_match_the_chunk() {
        // Every top-level repository source: a first viewport's rows, from a
        // window read only through them, are the rows the whole chunk's
        // window makes, and the window stops well short of the chunk.
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let offsets: Vec<usize> = (0..28).collect();
        let mut checked = 0;
        let mut shorter = 0;
        for entry in std::fs::read_dir(&root).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_none_or(|extension| extension != "rs") {
                continue;
            }
            let source = std::fs::read(&path).unwrap();
            let mut viewport = tree_highlighter(&source, &path, true);
            let rows = viewport.visible_rows(0, &offsets, true).unwrap();
            let mut chunk = tree_highlighter(&source, &path, true);
            let whole = chunk.rows(0, true).unwrap();
            let count = whole.rows.len();
            assert_eq!(rows.rows.len(), count);
            for offset in 0..count {
                if offset < offsets.len() {
                    assert_eq!(
                        rows.rows[offset],
                        whole.rows[offset],
                        "{} line {}",
                        path.display(),
                        offset + 1
                    );
                } else {
                    assert!(rows.rows[offset].is_empty(), "a row nobody asked for");
                }
            }
            if viewport.window_end() < chunk.window_end() {
                shorter += 1;
            }
            checked += 1;
        }
        assert!(checked > 10, "too few sources: {checked}");
        assert!(
            shorter * 2 > checked,
            "viewport windows read as far as chunk windows in {} of {checked} sources",
            checked - shorter
        );
    }

    #[test]
    fn tree_sitter_approximate_rows_see_a_comment_opened_far_above() {
        let source = comment_closing_in_chunk();
        let path = Path::new("deep.rs");
        let assets = Assets::load();
        let mut highlighter = tree_highlighter(source.as_bytes(), path, true);
        assert!(!highlighter.exact(), "rows wait for the whole parse");
        let approximate = highlighter.rows(22, true).unwrap();
        assert_eq!(highlighter.window_parses(), 1);
        let lookback = assets
            .highlighter(source.as_bytes(), path, None, None)
            .unwrap()
            .highlight_approximate(22, false)
            .unwrap()
            .rows;
        let exact = exact_chunk(&assets, source.as_bytes(), path, 22);
        let lines: Vec<&str> = source.lines().skip(22 * super::super::CHUNK).collect();
        for (offset, row) in approximate.rows.iter().enumerate() {
            assert_eq!(ov_text::strip_ansi(row), lines[offset], "row {offset}");
        }
        // Lines 2,816 to 2,830 are inside the comment.
        for offset in 0..15 {
            assert_eq!(
                approximate.rows[offset], exact[offset],
                "comment row {offset}"
            );
            assert_ne!(
                lookback[offset], exact[offset],
                "syntect's lookback starts inside the comment (row {offset})"
            );
        }
        let typed = approximate.typed.unwrap();
        assert!((0..super::super::CHUNK).all(|offset| typed.row(offset).is_some()));
    }

    #[test]
    fn whole_parse_runs_make_the_exact_rows_without_a_window() {
        let source = comment_closing_in_chunk();
        let path = Path::new("deep.rs");
        let mut window = tree_highlighter(source.as_bytes(), path, true);
        let approximate = window.rows(22, true).unwrap();
        let mut whole = tree_highlighter(source.as_bytes(), path, true);
        whole.install(Some(whole_runs(source.as_bytes(), path)));
        assert!(whole.exact());
        let exact = whole.rows(22, true).unwrap();
        assert_eq!(whole.window_parses(), 0, "exact rows parsed a window");
        // The window grew past the comment's opening: no colour changes
        // when the exact rows replace the approximate ones.
        assert_eq!(approximate.rows, exact.rows);
        assert!(exact.typed.unwrap().row(20).unwrap().runs.len() > 1);
    }

    #[test]
    fn a_failed_or_skipped_whole_parse_colours_from_window_parses() {
        let source = comment_closing_in_chunk();
        let path = Path::new("deep.rs");
        let mut failed = tree_highlighter(source.as_bytes(), path, true);
        failed.install(None);
        let mut large = tree_highlighter(source.as_bytes(), path, false);
        assert!(failed.exact() && large.exact());
        let rows = large.rows(22, true).unwrap();
        assert_eq!(failed.rows(22, true).unwrap().rows, rows.rows);
        assert_eq!(large.window_parses(), 1);
        let mut whole = tree_highlighter(source.as_bytes(), path, true);
        whole.install(Some(whole_runs(source.as_bytes(), path)));
        assert_eq!(whole.rows(22, false).unwrap().rows, rows.rows);
    }

    #[test]
    fn a_mode_without_tree_sitter_colouring_keeps_syntect_approximate_rows() {
        let source = comment_closing_in_chunk();
        let path = Path::new("deep.c");
        assert!(crate::mode::mode_for(path)
            .highlight()
            .tree_sitter()
            .is_none());
        let assets = Assets::load();
        let mut highlighter = assets
            .highlighter(source.as_bytes(), path, None, None)
            .unwrap();
        highlighter.highlight_approximate(22, false).unwrap();
        assert!(highlighter.parsed_lines > 0, "syntect's lookback ran");
    }

    fn nord() -> &'static Theme {
        let (themes, problems) =
            crate::tui::faces::parse_faces_file("[themes.nord]\nsyntax-theme = \"Nord\"\n");
        assert!(problems.is_empty());
        Assets::load().theme(themes.themes["nord"].settings.syntax_theme)
    }

    #[test]
    fn tree_sitter_retheme_restyles_rows_without_reparsing() {
        let source = comment_closing_in_chunk();
        let path = Path::new("deep.rs");
        for whole in [false, true] {
            let mut highlighter = tree_highlighter(source.as_bytes(), path, true);
            if whole {
                highlighter.install(Some(whole_runs(source.as_bytes(), path)));
            }
            let before = highlighter.rows(22, true).unwrap();
            highlighter.retheme(nord(), SyntaxFaces::default());
            let after = highlighter.rows(22, true).unwrap();
            assert_eq!(
                highlighter.window_parses(),
                usize::from(!whole),
                "the covering window was parsed again"
            );
            for (old, new) in before.rows.iter().zip(&after.rows) {
                assert_eq!(ov_text::strip_ansi(old), ov_text::strip_ansi(new));
            }
            assert_ne!(before.rows, after.rows, "the new theme changed no colour");
        }
    }

    /// The syntax faces `faces` (a `[faces]` table body) set.
    fn syntax_faces(faces: &str) -> SyntaxFaces {
        let (file, problems) = crate::tui::faces::parse_faces_file(&format!("[faces]\n{faces}"));
        assert!(problems.is_empty(), "{problems:?}");
        crate::tui::faces::activate(&[&file.faces]);
        let faces = crate::tui::faces::syntax_colours().faces;
        crate::tui::faces::activate(&[]);
        faces
    }

    #[test]
    fn a_syntax_face_colours_its_captures_over_the_syntax_theme() {
        let source = b"fn first() {\n    let s = \"text\";\n    if s.is_empty() { return; }\n}\n";
        let path = Path::new("faces.rs");
        let runs = whole_runs(source, path);
        let rows = |faces: SyntaxFaces| {
            let mut highlighter = tree_highlighter(source, path, true);
            highlighter.retheme(Assets::load().theme(None), faces);
            highlighter.install(Some(runs.clone()));
            highlighter.rows(0, false).unwrap().rows
        };
        let red = "\x1b[38;2;255;0;0m";
        let blue = "\x1b[38;2;0;0;255m";
        let plain = rows(SyntaxFaces::default());
        assert!(!plain.concat().contains(red));
        // `fn` and `let` are storage keywords; `if` and `return` keywords.
        let storage = rows(syntax_faces(
            "syntax-keyword-storage = { fg = \"#ff0000\", bold = true }",
        ));
        assert!(storage[0].starts_with("\x1b[1;38;2;255;0;0mfn"));
        assert!(storage[1].contains("1;38;2;255;0;0mlet"));
        assert!(!storage[2].contains(red), "{:?}", storage[2]);
        assert_eq!(storage[2], plain[2]);
        // The family face reaches every keyword; the narrower one wins.
        let family = rows(syntax_faces(
            "syntax-keyword = { fg = \"#ff0000\" }\nsyntax-keyword-storage = { fg = \"#0000ff\" }",
        ));
        assert!(family[0].starts_with(&format!("{blue}fn")));
        assert!(family[2].contains(&format!("{red}if")));
        assert!(family[2].contains(&format!("{red}return")));
        for (row, plain) in family.iter().zip(&plain) {
            assert_eq!(ov_text::strip_ansi(row), ov_text::strip_ansi(plain));
        }
        // A face that sets only an attribute keeps the theme's colour.
        let bold = rows(syntax_faces("syntax-string = { bold = true }"));
        let string_colour = plain[1]
            .split("\x1b[")
            .find(|part| part.ends_with("m\"text\""))
            .unwrap()
            .to_owned();
        assert!(bold[1].contains(&format!("\x1b[1;{string_colour}")));
    }

    #[test]
    fn tree_sitter_rows_follow_syntect_line_rules() {
        let mut source = "\u{feff}fn first() {}\r\nlet s = \"".as_bytes().to_vec();
        source.extend(std::iter::repeat_n(b'x', LONG_LINE + 10));
        source.extend_from_slice(b"\";\nlet bad = \"\xff\xfe\";\nfn after() -> u8 { 1 }\n");
        let path = Path::new("rules.rs");
        let assets = Assets::load();
        let exact = exact_chunk(&assets, &source, path, 0);
        let strip = |rows: &[String]| {
            rows.iter()
                .map(|row| ov_text::strip_ansi(row))
                .collect::<Vec<_>>()
        };
        let mut window = tree_highlighter(&source, path, true);
        let mut whole = tree_highlighter(&source, path, true);
        whole.install(Some(whole_runs(&source, path)));
        for rows in [window.rows(0, true).unwrap(), whole.rows(0, true).unwrap()] {
            assert_eq!(strip(&rows.rows), strip(&exact));
            assert_eq!(ov_text::strip_ansi(&rows.rows[0]), "fn first() {}");
            assert!(rows.rows[0].contains("\x1b["), "the first row is coloured");
            assert!(
                !rows.rows[1].contains("\x1b[0m\x1b["),
                "a long row is one region"
            );
            assert!(ov_text::strip_ansi(&rows.rows[2]).contains('\u{fffd}'));
            assert!(rows.typed.unwrap().row(3).unwrap().runs.len() > 1);
        }
    }

    #[test]
    fn tree_sitter_rows_allocate_no_more_than_syntect() {
        let source = comment_closing_in_chunk();
        let path = Path::new("deep.rs");
        let assets = Assets::load();
        let mut window = tree_highlighter(source.as_bytes(), path, true);
        let mut whole = tree_highlighter(source.as_bytes(), path, true);
        whole.install(Some(whole_runs(source.as_bytes(), path)));
        let mut syntect = assets
            .highlighter(source.as_bytes(), path, None, None)
            .unwrap();
        // Warm: the window is parsed and the paint buffer sized.
        window.rows(22, true).unwrap();
        whole.rows(22, true).unwrap();
        syntect.highlight_approximate(22, true).unwrap();
        let count = |rows: &mut dyn FnMut()| crate::alloc_count::count_allocations(rows).1;
        let window_allocations = count(&mut || drop(window.rows(22, true).unwrap()));
        let again = count(&mut || drop(window.rows(22, true).unwrap()));
        let whole_allocations = count(&mut || drop(whole.rows(22, true).unwrap()));
        let whole_again = count(&mut || drop(whole.rows(22, true).unwrap()));
        let syntect_allocations = count(&mut || drop(syntect.highlight_approximate(22, true)));
        assert_eq!(window.window_parses(), 1);
        assert_eq!(window_allocations, again, "reused storage grew");
        assert_eq!(whole_allocations, whole_again, "reused storage grew");
        // The run → row path allocates the rows, their strings and the
        // typed chunk only: no more than the window path, which also paints.
        assert!(
            whole_allocations <= window_allocations,
            "whole rows {whole_allocations}, window rows {window_allocations}"
        );
        assert!(
            window_allocations < syntect_allocations,
            "tree-sitter rows {window_allocations}, syntect rows {syntect_allocations}"
        );
    }

    #[test]
    fn a_cancelled_whole_parse_stops_without_colours_or_outline() {
        // About 3 MiB of Rust: long enough that the cancel lands mid-parse.
        let source: String = (0..120_000)
            .map(|i| format!("fn f{i}(value: u32) -> u32 {{ value + {i} }}\n"))
            .collect();
        let (started, wait) = std::sync::mpsc::channel();
        let (done, finished) = std::sync::mpsc::channel();
        let job = crate::worker::WorkerJob::spawn("Whole parse test", move |permit| {
            let mode = &crate::mode::RUST_MODE;
            let starts = crate::resource::line_starts(source.as_bytes());
            started.send(()).unwrap();
            let mut outlined = false;
            let mut coloured = false;
            let result = parse_whole(
                mode.highlight().tree_sitter().unwrap(),
                mode,
                source.as_bytes(),
                &starts,
                Some(&mut |_| outlined = true),
                &mut |_| coloured = true,
                permit,
            );
            done.send((result, outlined, coloured)).unwrap();
            Ok(())
        });
        wait.recv().unwrap();
        drop(job);
        let (result, outlined, coloured) = finished
            .recv_timeout(std::time::Duration::from_secs(30))
            .unwrap();
        assert_eq!(result, Err("cancelled".to_owned()));
        assert!(!outlined && !coloured);
    }

    /// The outline `parse_whole` walks from its tree, and the one
    /// `source_outline::parse` makes (by pieces above 256 KiB).
    fn outlines(
        source: &[u8],
    ) -> (
        Vec<crate::source_outline::Symbol>,
        Vec<crate::source_outline::Symbol>,
    ) {
        let mode = &crate::mode::RUST_MODE;
        let starts = crate::resource::line_starts(source);
        let mut shared = None;
        parse_whole(
            mode.highlight().tree_sitter().unwrap(),
            mode,
            source,
            &starts,
            Some(&mut |symbols| shared = Some(symbols)),
            &mut |_| {},
            &crate::worker::WorkerPermit::for_test(),
        )
        .unwrap();
        (shared.unwrap(), crate::source_outline::parse(mode, source))
    }

    #[test]
    fn the_shared_parse_outline_equals_the_outline_parse() {
        for file in [
            "src/tui/source_view.rs",
            "src/tui.rs",
            "src/tui/faces.rs",
            "src/source_outline.rs",
            "src/mode.rs",
        ] {
            let (_, text) = crate::test_fixtures::SOURCES
                .iter()
                .find(|(path, _)| *path == file)
                .expect("source is embedded");
            let (shared, parsed) = outlines(text.as_bytes());
            assert!(!shared.is_empty());
            assert_eq!(shared, parsed, "{file}");
        }
    }

    /// The same over the deep-open fixtures (`OV_ORACLE_DIR`, default
    /// `~/.cache/org-view/deep-open-timing`).
    #[test]
    #[ignore = "large fixtures; run in release"]
    fn the_shared_parse_outline_equals_the_outline_parse_on_fixtures() {
        let dir = std::env::var("OV_ORACLE_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|_| {
                std::path::PathBuf::from(std::env::var("HOME").expect("HOME"))
                    .join(".cache/org-view/deep-open-timing")
            });
        for name in ["mode.rs", "big.rs", "huge.rs"] {
            let source = std::fs::read(dir.join(name)).unwrap();
            let (shared, parsed) = outlines(&source);
            assert_eq!(shared, parsed, "{name}");
            println!("outline file={name} symbols={}", shared.len());
        }
    }
}
