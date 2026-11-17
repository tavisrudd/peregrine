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
    collections::VecDeque,
    fmt::Write as _,
    ops::Range,
    path::Path,
    sync::Arc,
    sync::{Mutex, OnceLock},
};

use crate::mode::ModeCapabilities as _;
use bat::{SyntaxMapping, assets::HighlightingAssets};
use syntect::{
    highlighting::{
        Color, FontStyle, HighlightIterator, HighlightState, Highlighter, Style, Theme,
    },
    parsing::{ParseState, ScopeStack, SyntaxReference, SyntaxSet},
};

use super::typed_syntax::{SyntaxChunk, TypedChunkBuilder};
use crate::faces::{SyntaxColours, SyntaxTheme};
use pere_syntax::ts_highlight::TreeSitterColour;

/// Colour one bounded excerpt on its worker using the source view's grammars.
/// A snippet starts a fresh parser: multiline context before it is unavailable.
/// The caller supplies the excerpt's selected mode. With `colours` a
/// tree-sitter mode uses its capability; otherwise syntect uses the mode's
/// syntax with the filename fallback.
pub(crate) fn highlight_excerpt(
    text: &str,
    path: &Path,
    syntax: Option<SyntaxTheme>,
    mode: &'static pere_core::mode::MajorMode,
    colours: Option<SyntaxColours>,
    permit: &crate::worker::WorkerPermit,
) -> Option<String> {
    permit.check().ok()?;
    if text.is_empty() || text.len() > 1024 || text.contains(['\n', '\r', '\x1b']) {
        return None;
    }
    // Source workers already guard bat grammar panics; an optional excerpt
    // must use the same plaintext fallback rather than fail the directory query.
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if let Some(colours) = colours
            && let Some(colour) = mode.highlight().tree_sitter()
        {
            let mut styled = String::new();
            visit_tree_rows(
                text.as_bytes(),
                mode,
                colour,
                colours,
                permit,
                |row, ending| {
                    styled.push_str(row);
                    debug_assert!(ending.is_empty());
                    Ok(())
                },
            )
            .ok()?;
            return Some(styled);
        }
        let assets = Assets::load();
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
    result.filter(|styled| pere_text::strip_ansi(styled) == text)
}

/// Highlight ordered source lines with exact prefix context on the worker.
pub(crate) fn highlight_ordered_rows(
    text: &str,
    path: &Path,
    mode: &'static pere_core::mode::MajorMode,
    lines: &[usize],
    mut check: impl FnMut() -> Result<(), String>,
) -> Result<Vec<(usize, String)>, String> {
    check()?;
    let assets = Assets::load();
    let mut highlighter = assets.highlighter_with_fallback(
        text.as_bytes(),
        None,
        path,
        mode.highlight().syntax(),
        mode.highlight().fallback_syntax(),
        None,
    )?;
    highlighter.ordered_rows(lines, check)
}

/// Visit tree-sitter rows in bounded chunks on the calling worker. The caller
/// chooses the mode and appearance once and owns output framing.
pub(crate) fn visit_tree_rows(
    source: &[u8],
    mode: &'static pere_core::mode::MajorMode,
    colour: &'static TreeSitterColour,
    colours: SyntaxColours,
    permit: &crate::worker::WorkerPermit,
    mut visit: impl FnMut(&str, &[u8]) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let check = || permit.check().map_err(std::io::Error::other);
    check()?;
    let starts = Arc::new(crate::resource::line_starts(source));
    let whole = source.len() <= WHOLE_PARSE_BYTES;
    let mut highlighter =
        TreeHighlighter::new(source, Some(Arc::clone(&starts)), colour, colours, whole);
    if whole {
        let mut runs = None;
        parse_whole(
            colour,
            mode,
            source,
            &starts,
            None,
            &mut |result| runs = result,
            permit,
        )
        .map_err(std::io::Error::other)?;
        highlighter.install(runs.map(Arc::new));
    }
    for chunk in 0..starts.len().div_ceil(super::CHUNK) {
        check()?;
        let rows = highlighter
            .rows(chunk, false)
            .map_err(std::io::Error::other)?
            .rows;
        for (index, row) in rows.iter().enumerate() {
            check()?;
            let line = chunk * super::CHUNK + index;
            let end = starts.get(line + 1).copied().unwrap_or(source.len());
            let start = starts[line];
            let ending = if source[start..end].ends_with(b"\r\n") {
                &b"\r\n"[..]
            } else if source[start..end].ends_with(b"\n") {
                &b"\n"[..]
            } else {
                &b""[..]
            };
            visit(row, ending)?;
        }
    }
    Ok(())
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

/// Bounded capture palettes, independent of bat's lazily loaded grammars.
/// Only highlight workers acquire this lock or construct palettes.
const PALETTE_CACHE_LIMIT: usize = 16;
type PaletteEntry = (
    SyntaxColours,
    &'static [&'static str],
    Arc<ts_colour::Palette>,
);
static PALETTES: Mutex<VecDeque<PaletteEntry>> = Mutex::new(VecDeque::new());

fn capture_palette(
    names: &'static [&'static str],
    colours: SyntaxColours,
) -> Arc<ts_colour::Palette> {
    let mut cache = PALETTES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    cached_palette(&mut cache, names, colours)
}

fn cached_palette(
    cache: &mut VecDeque<PaletteEntry>,
    names: &'static [&'static str],
    colours: SyntaxColours,
) -> Arc<ts_colour::Palette> {
    if let Some(index) = cache
        .iter()
        .position(|(key, captures, _)| *key == colours && *captures == names)
    {
        let entry = cache.remove(index).expect("palette index exists");
        let palette = Arc::clone(&entry.2);
        cache.push_back(entry);
        return palette;
    }
    let _stage = crate::event_trace::stage("capture palette");
    let palette = Arc::new(ts_colour::Palette::new(
        names,
        theme(colours.theme),
        colours.faces,
    ));
    if cache.len() == PALETTE_CACHE_LIMIT {
        cache.pop_front();
    }
    cache.push_back((colours, names, Arc::clone(&palette)));
    palette
}

static DEFAULT_THEME: OnceLock<Theme> = OnceLock::new();

/// The colours of `syntax`, else bat's default theme. Only that theme is
/// unpacked, not bat's syntax set, so a tree-sitter source loads no grammar
/// assets.
pub(super) fn theme(syntax: Option<SyntaxTheme>) -> &'static Theme {
    syntax.map_or_else(
        || DEFAULT_THEME.get_or_init(|| HighlightingAssets::from_binary().get_theme("").clone()),
        crate::render::syntax_theme_colours,
    )
}

/// Load the active syntax theme on a worker unless it is loaded, so the
/// first highlighter of a picker's preview finds it ready rather than
/// deserializing it on the preview's key path.
pub(super) fn prefetch_theme() {
    let syntax = crate::faces::syntax_colours().theme;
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

/// Syntaxes bat lacks (Singular), in a set of their own, built on the first
/// lookup that misses bat's set.
fn extra_syntax_set() -> &'static SyntaxSet {
    static EXTRA: OnceLock<SyntaxSet> = OnceLock::new();
    EXTRA.get_or_init(crate::render::singular_syntax::singular_syntax_set)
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
            let absolute = crate::paths::absolute_from_working_directory(path);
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
        .or_else(|| fallback.and_then(|token| syntax_set.find_syntax_by_token(token)));
        // Only a miss in bat's set consults the syntaxes bat lacks.
        let (syntax_set, found) = match found {
            Some(found) => (syntax_set, found),
            None => language
                .or(fallback)
                .and_then(|token| {
                    let extra = extra_syntax_set();
                    extra
                        .find_syntax_by_token(token)
                        .filter(|found| !std::ptr::eq(*found, extra.find_syntax_plain_text()))
                        .map(|found| (extra, found))
                })
                .unwrap_or_else(|| (syntax_set, syntax_set.find_syntax_plain_text())),
        };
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
        regions: Vec<pere_syntax::highlight::EmbeddedRegion>,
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
            if let Some(region) = embedded.as_ref()
                && state.embedded.is_none()
            {
                state.embedded = Some(EmbeddedState {
                    parse: ParseState::new(region.syntax),
                    highlight: HighlightState::new(&self.highlighter, ScopeStack::new()),
                });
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
            if too_long && let Some(first) = base.first_mut() {
                first.1 = &line;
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

    /// Advance the exact cursor through sorted, one-based source lines.
    fn ordered_rows(
        &mut self,
        lines: &[usize],
        mut check: impl FnMut() -> Result<(), String>,
    ) -> Result<Vec<(usize, String)>, String> {
        let mut result = Vec::with_capacity(lines.len());
        for &line in lines {
            check()?;
            let Some(index) = line.checked_sub(1) else {
                continue;
            };
            if index >= self.line_starts.len() {
                continue;
            }
            let chunk = index / self.chunk;
            let offset = index % self.chunk;
            let rows = self.highlight_visible(chunk, &[offset], false)?.rows;
            result.push((line, rows.into_iter().nth(offset).unwrap()));
        }
        check()?;
        Ok(result)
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
        if index == 0
            && let Some(stripped) = line.strip_prefix('\u{feff}')
        {
            return stripped.to_owned().into();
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
    mode: &'static pere_core::mode::MajorMode,
    source: &[u8],
    starts: &[usize],
    outline: Option<&mut dyn FnMut(Vec<pere_syntax::outline::Symbol>)>,
    runs: &mut dyn FnMut(Option<ColourRuns>),
    permit: &crate::worker::WorkerPermit,
) -> Result<(), String> {
    permit.check()?;
    let language = colour.grammar.language();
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
            outline(crate::source_outline::parse(mode, source)?);
        }
        runs(None);
        return Ok(());
    };
    if let Some(outline) = outline {
        // The outline must walk trees of the grammar parsed; otherwise it
        // parses for itself.
        let shared = mode
            .symbols()
            .and_then(|symbols| symbols.tree_grammar())
            .is_some_and(|outline| outline == colour.grammar);
        let symbols = match shared
            .then(|| crate::source_outline::parse_tree(mode, tree.root_node(), source))
            .flatten()
        {
            Some(symbols) => symbols?,
            None => crate::source_outline::parse(mode, source)?,
        };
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
        colours: SyntaxColours,
        whole: bool,
    ) -> Self {
        Self {
            source,
            line_starts: line_starts
                .unwrap_or_else(|| Arc::new(crate::resource::line_starts(source))),
            chunk: super::CHUNK,
            colourer: ts_colour::TreeColourer::new(
                colour,
                capture_palette(colour.capture_names, colours),
            ),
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

    /// Use the captured colours from now on; nothing is parsed again.
    pub(super) fn retheme(&mut self, colours: SyntaxColours) {
        self.colourer
            .retheme(capture_palette(self.colourer.capture_names(), colours));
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
mod tests;
