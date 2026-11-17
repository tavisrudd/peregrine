//! Source and example blocks inside Org and Markdown: syntax highlighting
//! through bat's grammars, the block frame, and the background highlight
//! cache the viewer fills off the UI thread.

use super::{
    CodeBlockSpan, Drawn, FRAME_BG, FRAME_COLOR, ORG_TARGET_COLOR, glyph_len, org_link_close,
    visible_width,
};
use crate::faces::{self, SyntaxTheme};
use std::borrow::Cow;
use std::sync::{Once, OnceLock};
use syntect::{
    easy::HighlightLines,
    highlighting::{Color, Theme, ThemeSet},
    parsing::SyntaxSet,
};
use unicode_width::UnicodeWidthChar;

fn syntax_set() -> &'static SyntaxSet {
    static SYNTAXES: OnceLock<SyntaxSet> = OnceLock::new();
    SYNTAXES.get_or_init(SyntaxSet::load_defaults_nonewlines)
}

/// The colours of source blocks: the theme's syntax theme, else syntect's
/// `base16-ocean.dark`.
fn block_theme(syntax: Option<SyntaxTheme>) -> &'static Theme {
    static THEMES: OnceLock<ThemeSet> = OnceLock::new();
    syntax.map_or_else(
        || &THEMES.get_or_init(ThemeSet::load_defaults).themes["base16-ocean.dark"],
        syntax_theme_colours,
    )
}

/// The colours of syntax theme `theme`, loaded from bat's theme set the
/// first time and kept with the handle.
pub(crate) fn syntax_theme_colours(theme: SyntaxTheme) -> &'static Theme {
    theme.colours(|name| {
        bat::assets::HighlightingAssets::from_binary()
            .get_theme(name)
            .clone()
    })
}

pub(crate) fn install_worker_panic_hook() {
    static INSTALLED: Once = Once::new();
    INSTALLED.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if crate::worker::current_thread_name()
                .as_deref()
                .is_some_and(crate::panic_report::is_expected_worker_panic)
            {
                return;
            }
            previous(info);
        }));
    });
}

pub(super) fn syntax_extension(language: &str) -> &str {
    match language {
        "sh" | "bash" | "shell" | "zsh" => "sh",
        "python" | "py" => "py",
        "emamux" | "emamux-py" => "py",
        "emamux-sh" => "sh",
        "emamux-sql" => "sql",
        "rust" | "rs" => "rs",
        "emacs-lisp" | "elisp" | "lisp" => "lisp",
        "javascript" | "js" => "js",
        "typescript" | "ts" => "ts",
        "nix" => "nix",
        "yaml" => "yaml",
        "markdown" | "md" => "md",
        "toml" => "toml",
        other => other,
    }
}

fn literal_target_ranges(source: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    for (open, close) in [("(ref:", ")"), ("<<", ">>")] {
        let mut cursor = 0;
        while let Some(relative) = source[cursor..].find(open) {
            let start = cursor + relative;
            let content_start = start + open.len();
            let Some(relative_end) = source[content_start..].find(close) else {
                break;
            };
            let end = content_start + relative_end + close.len();
            if end > content_start + close.len()
                && !(open == "<<" && source[content_start..].starts_with('<'))
            {
                ranges.push((start, end));
            }
            cursor = end;
        }
    }
    ranges.sort_unstable();
    ranges
}

/// Undo Org's comma quoting of a block line: `,* x` shows as `* x` and
/// `,,#+y` as `,#+y`, as Org does when it exports the block.
fn comma_unescape(line: &str) -> Cow<'_, str> {
    let indent = line.len() - line.trim_start().len();
    let rest = &line[indent..];
    let after = rest.trim_start_matches(',');
    if rest.starts_with(',') && (after.starts_with('*') || after.starts_with("#+")) {
        Cow::Owned(format!("{}{}", &line[..indent], &rest[1..]))
    } else {
        Cow::Borrowed(line)
    }
}

pub(super) struct CodeBlock {
    label: String,
    end_marker: String,
    width: usize,
    highlighter: Option<BlockHighlighter>,
    markdown: bool,
    fence: Option<(char, usize)>,
    fenced_highlighter: Option<BlockHighlighter>,
    /// The colours of this block and of the blocks fenced inside it.
    theme: &'static Theme,
    resolved: &'static faces::ResolvedTheme,
    display_runs: Vec<super::provenance::Run>,
    source_runs: Vec<super::provenance::Run>,
    content_runs: Vec<super::provenance::Run>,
}

/// A block's highlighter with the syntax set its syntax came from.
type BlockHighlighter = (HighlightLines<'static>, &'static SyntaxSet);

/// The default set's syntax for `language`; only a miss there consults the
/// syntaxes bat lacks, through the same lookup as the source view.
fn block_highlighter(language: &str, theme: &'static Theme) -> BlockHighlighter {
    let syntaxes = syntax_set();
    let (set, syntax) = syntaxes
        .find_syntax_by_extension(syntax_extension(language))
        .or_else(|| syntaxes.find_syntax_by_token(language))
        .map(|found| (syntaxes, found))
        .or_else(|| super::singular_syntax::find_extra_syntax(language))
        .unwrap_or_else(|| (syntaxes, syntaxes.find_syntax_plain_text()));
    (HighlightLines::new(syntax, theme), set)
}

/// `source` with each bracket link shown as its label, and per link the
/// label's range of the shown text and the target's range of `source`.
#[allow(clippy::type_complexity)] // Two ranges per link, used together.
fn block_link_labels<'a, const MAPPED: bool>(
    source: &'a str,
    runs: &mut Vec<super::provenance::Run>,
) -> (Cow<'a, str>, Vec<((usize, usize), (usize, usize))>) {
    runs.clear();
    if !source.contains("[[") {
        if MAPPED && !source.is_empty() {
            runs.push(super::provenance::Run {
                kind: super::provenance::Kind::Copied,
                rendered: 0..source.len(),
                source: 0..source.len(),
            });
        }
        return (Cow::Borrowed(source), Vec::new());
    }
    let mut display = String::with_capacity(source.len());
    let mut links = Vec::new();
    let mut cursor = 0;
    while let Some(relative) = source[cursor..].find("[[") {
        let start = cursor + relative;
        let Some(relative_end) = org_link_close(&source[start + 2..]) else {
            break;
        };
        let end = start + 2 + relative_end + 2;
        super::provenance::copy_if::<MAPPED>(&mut display, runs, &source[cursor..start], cursor);
        let raw = &source[start + 2..end - 2];
        let (target, raw_label) = raw.split_once("][").unwrap_or((raw, raw));
        let label = if raw_label.is_empty() {
            target
        } else {
            raw_label
        };
        let label_start = display.len();
        let label_source =
            pere_text::checked_substr_range(source, label, "label borrows from source").start;
        super::provenance::hidden_if::<MAPPED>(runs, display.len(), start..label_source);
        super::provenance::copy_if::<MAPPED>(&mut display, runs, label, label_source);
        super::provenance::hidden_if::<MAPPED>(
            runs,
            display.len(),
            label_source + label.len()..end,
        );
        let target_start = start + 2;
        links.push((
            (label_start, display.len()),
            (target_start, target_start + target.len()),
        ));
        cursor = end;
    }
    super::provenance::copy_if::<MAPPED>(&mut display, runs, &source[cursor..], cursor);
    (Cow::Owned(display), links)
}

/// Classify the complete block label before either writer truncates it.
/// Label spelling and frame geometry remain explicit caller inputs.
pub(super) fn block_label_mapped<const MAPPED: bool>(
    label: &str,
    positions: Option<(&str, usize)>,
    text: &mut String,
    runs: &mut Vec<super::provenance::Run>,
) {
    text.clear();
    runs.clear();
    let fields = positions.and_then(|(opener, base)| {
        let kind = super::strip_prefix_ascii_ci(opener.trim_start(), crate::org_scan::BLOCK_BEGIN)?
            .split_whitespace()
            .next()?;
        let qualifier = opener.split_whitespace().nth(1);
        let fields = if kind.eq_ignore_ascii_case("src") || kind.eq_ignore_ascii_case("export") {
            [Some(qualifier.unwrap_or(kind)), None]
        } else {
            [Some(kind), qualifier]
        };
        Some((opener, base, fields))
    });
    for (at, ch) in label.char_indices() {
        let mut proven = false;
        if let Some((opener, base, fields)) = fields {
            let mut start = 1;
            for field in fields.into_iter().flatten() {
                if start <= at
                    && at < start + field.len()
                    && let Some(original) =
                        field.get(at - start..).and_then(|rest| rest.chars().next())
                    && (ch == original || ch.eq_ignore_ascii_case(&original))
                {
                    let source = base
                        + (pere_text::checked_substr_range(
                            opener,
                            field,
                            "field borrows from opener",
                        )
                        .start)
                        + at
                        - start;
                    let mut buffer = [0; 4];
                    let glyph = ch.encode_utf8(&mut buffer);
                    if ch == original {
                        super::provenance::copy_if::<MAPPED>(text, runs, glyph, source);
                    } else {
                        super::provenance::replacement_if::<MAPPED>(
                            text,
                            runs,
                            glyph,
                            source..source + original.len_utf8(),
                        );
                    }
                    proven = true;
                }
                start += field.len() + 1;
            }
        }
        if !proven {
            let mut buffer = [0; 4];
            let glyph = ch.encode_utf8(&mut buffer);
            if positions.is_none() || ch.is_whitespace() || matches!(ch, '…' | '⤷') {
                super::provenance::decoration_if::<MAPPED>(text, runs, glyph);
            } else {
                text.push_str(glyph);
            }
        }
    }
}

/// Optional canonical placements use the same row emitter as raw-source proof.
trait BlockRecipe {
    fn admit(
        &mut self,
        _text: &str,
        _runs: &[super::provenance::Run],
        _source: &str,
        _base: usize,
    ) {
    }
    fn glyph(&mut self, _run: super::provenance::Run, _proof: &[super::provenance::Run]) {}
    fn row(&mut self, _bytes: usize, _destination: usize) {}
    fn finish_row(
        &mut self,
        _accepted: bool,
        _window: std::ops::Range<usize>,
        _source_bearing: bool,
    ) {
    }
}
struct NoBlockRecipe;
impl BlockRecipe for NoBlockRecipe {}
struct BorrowedBlockRecipe<'a> {
    joined: &'a mut super::conversion::Joined,
    layout: &'a mut super::conversion::Layout,
    copies: &'a mut Vec<super::provenance::Run>,
    checkpoint: Option<super::conversion::Checkpoint>,
}
impl BlockRecipe for BorrowedBlockRecipe<'_> {
    fn admit(&mut self, text: &str, runs: &[super::provenance::Run], source: &str, base: usize) {
        self.copies.clear();
        if text.is_empty() && source.is_empty() {
            self.joined.admit_fragment_at(
                text,
                &[super::provenance::Run {
                    kind: super::provenance::Kind::Copied,
                    rendered: 0..0,
                    source: base..base,
                }],
                source,
                base,
                0,
            );
        } else {
            self.joined.admit_fragment_at(text, runs, source, base, 0);
        }
    }
    fn glyph(&mut self, run: super::provenance::Run, proof: &[super::provenance::Run]) {
        super::conversion::push_emission_slice(self.copies, run, proof);
    }
    fn row(&mut self, bytes: usize, destination: usize) {
        self.checkpoint = Some(self.layout.checkpoint());
        self.joined
            .capture_window(self.copies, 0..bytes, destination, self.layout);
        self.copies.clear();
    }
    fn finish_row(&mut self, accepted: bool, window: std::ops::Range<usize>, source_bearing: bool) {
        if let Some(checkpoint) = self.checkpoint.take() {
            if accepted {
                self.layout
                    .register_since(window, checkpoint, source_bearing);
            } else {
                self.layout.rollback(checkpoint);
            }
        }
    }
}

impl CodeBlock {
    /// A block in the active theme's syntax colours.
    #[cfg(test)]
    pub(crate) fn new(
        kind: &str,
        label: &str,
        syntax_language: Option<&str>,
        available_width: usize,
        color: bool,
    ) -> Self {
        Self::new_in(
            kind,
            label,
            syntax_language,
            available_width,
            color,
            faces::current(),
        )
    }

    pub(crate) fn new_in(
        kind: &str,
        label: &str,
        syntax_language: Option<&str>,
        available_width: usize,
        color: bool,
        resolved: &'static faces::ResolvedTheme,
    ) -> Self {
        Self::with_syntax(
            kind,
            label,
            syntax_language,
            available_width,
            color,
            resolved,
        )
    }

    /// A block in `syntax`'s colours, for a highlighter off the thread
    /// that chose them.
    fn with_syntax(
        kind: &str,
        label: &str,
        syntax_language: Option<&str>,
        available_width: usize,
        color: bool,
        resolved: &'static faces::ResolvedTheme,
    ) -> Self {
        let theme = block_theme(resolved.settings().syntax_theme);
        let highlighter = syntax_language
            .filter(|_| color)
            .map(|language| block_highlighter(language, theme));
        Self {
            label: label.to_owned(),
            end_marker: format!("{}{kind}", crate::org_scan::BLOCK_END),
            width: available_width.max(8),
            highlighter,
            markdown: syntax_language.is_some_and(|lang| matches!(lang, "md" | "markdown")),
            fence: None,
            fenced_highlighter: None,
            theme,
            resolved,
            display_runs: Vec::new(),
            source_runs: Vec::new(),
            content_runs: Vec::new(),
        }
    }

    pub(super) fn border(&self, top: bool, color: bool) -> String {
        self.border_mapped::<false>(top, color, None, &mut Vec::new(), None)
    }

    pub(super) fn border_mapped<const MAPPED: bool>(
        &self,
        top: bool,
        color: bool,
        positions: Option<(&str, usize)>,
        runs: &mut Vec<super::provenance::Run>,
        recipe: Option<(
            &mut super::conversion::Joined,
            &mut super::conversion::Layout,
            &mut Vec<super::provenance::Run>,
        )>,
    ) -> String {
        match recipe {
            Some((joined, layout, copies)) => {
                joined.clear();
                copies.clear();
                let mut recipe = BorrowedBlockRecipe {
                    joined,
                    layout,
                    copies,
                    checkpoint: None,
                };
                let output = self.border_mapped_recipe::<MAPPED, _>(
                    top,
                    color,
                    positions,
                    runs,
                    &mut recipe,
                );
                // Block leases have been captured into layout; paragraph scratch
                // must not inherit this producer's converted byte domain.
                recipe.joined.clear();
                recipe.copies.clear();
                output
            }
            None => self.border_mapped_recipe::<MAPPED, _>(
                top,
                color,
                positions,
                runs,
                &mut NoBlockRecipe,
            ),
        }
    }

    fn border_mapped_recipe<const MAPPED: bool, R: BlockRecipe>(
        &self,
        top: bool,
        color: bool,
        positions: Option<(&str, usize)>,
        runs: &mut Vec<super::provenance::Run>,
        recipe: &mut R,
    ) -> String {
        runs.clear();
        let mut out = String::new();
        if color {
            super::provenance::appearance_if::<MAPPED>(
                &mut out,
                runs,
                self.resolved.face(FRAME_BG).ansi,
            );
            super::provenance::appearance_if::<MAPPED>(
                &mut out,
                runs,
                self.resolved.face(FRAME_COLOR).ansi,
            );
        }
        super::provenance::decoration_if::<MAPPED>(&mut out, runs, if top { "╭─" } else { "╰" });
        if top {
            let label = format!(" {} ", self.label);
            let mut label_text = String::new();
            let mut label_runs = Vec::new();
            block_label_mapped::<MAPPED>(&label, positions, &mut label_text, &mut label_runs);
            if let Some((opener, base)) = positions {
                recipe.admit(&label_text, &label_runs, opener, base);
            }
            let (end, _) = super::glyph_prefix(&label_text, self.width.saturating_sub(4));
            let label = &label_text[..end];
            if MAPPED {
                super::provenance::compose_classified(
                    runs,
                    &[super::provenance::Run {
                        kind: super::provenance::Kind::Copied,
                        rendered: out.len()..out.len() + end,
                        source: 0..end,
                    }],
                    &label_runs,
                );
            }
            recipe.glyph(
                super::provenance::Run {
                    kind: super::provenance::Kind::Copied,
                    rendered: 0..end,
                    source: 0..end,
                },
                &[],
            );
            recipe.row(end, out.len());
            out.push_str(label);
            super::provenance::decoration_repeat_if::<MAPPED>(
                &mut out,
                runs,
                "─",
                self.width.saturating_sub(3 + visible_width(label)),
            );
        } else {
            super::provenance::decoration_repeat_if::<MAPPED>(
                &mut out,
                runs,
                "─",
                self.width.saturating_sub(2),
            );
        }
        super::provenance::decoration_if::<MAPPED>(&mut out, runs, if top { "╮" } else { "╯" });
        if color {
            super::provenance::appearance_if::<MAPPED>(&mut out, runs, "\x1b[0m");
        }
        if !top {
            recipe.row(0, 0);
        }
        let (source, base) = positions.unwrap_or(("", 0));
        recipe.finish_row(
            super::conversion::Conversion::validates(&out, runs, source, base),
            0..out.len(),
            runs.iter().any(|run| run.kind.has_source()),
        );
        out
    }

    /// One content line's rows. With `drawn` (the line's source offset and
    /// a list), the links the rows draw are added to the list.
    pub(super) fn content(
        &mut self,
        source: &str,
        color: bool,
        drawn: Option<(usize, &mut Vec<Drawn>)>,
        row_limit: Option<usize>,
    ) -> Vec<String> {
        if row_limit.is_none() {
            self.content_mapped::<false>(source, color, drawn, (0, &mut Vec::new()), None)
        } else {
            self.content_mapped_with_budget::<false>(
                source,
                color,
                drawn,
                (0, &mut Vec::new()),
                None,
                row_limit,
            )
        }
    }
    pub(super) fn content_mapped<const MAPPED: bool>(
        &mut self,
        source: &str,
        color: bool,
        drawn: Option<(usize, &mut Vec<Drawn>)>,
        positions: (usize, &mut Vec<super::provenance::Run>),
        recipe: Option<(
            &mut super::conversion::Joined,
            &mut super::conversion::Layout,
            &mut Vec<super::provenance::Run>,
        )>,
    ) -> Vec<String> {
        self.content_mapped_with_budget::<MAPPED>(source, color, drawn, positions, recipe, None)
    }

    pub(super) fn content_mapped_with_budget<const MAPPED: bool>(
        &mut self,
        source: &str,
        color: bool,
        drawn: Option<(usize, &mut Vec<Drawn>)>,
        positions: (usize, &mut Vec<super::provenance::Run>),
        recipe: Option<(
            &mut super::conversion::Joined,
            &mut super::conversion::Layout,
            &mut Vec<super::provenance::Run>,
        )>,
        row_limit: Option<usize>,
    ) -> Vec<String> {
        match recipe {
            Some((joined, layout, copies)) => {
                joined.clear();
                copies.clear();
                let mut recipe = BorrowedBlockRecipe {
                    joined,
                    layout,
                    copies,
                    checkpoint: None,
                };
                let output = self.content_mapped_recipe::<MAPPED, _>(
                    source,
                    color,
                    drawn,
                    positions,
                    &mut recipe,
                    row_limit,
                );
                // Block leases have been captured into layout; paragraph scratch
                // must not inherit this producer's converted byte domain.
                recipe.joined.clear();
                recipe.copies.clear();
                output
            }
            None => self.content_mapped_recipe::<MAPPED, _>(
                source,
                color,
                drawn,
                positions,
                &mut NoBlockRecipe,
                row_limit,
            ),
        }
    }

    fn content_mapped_recipe<const MAPPED: bool, R: BlockRecipe>(
        &mut self,
        source: &str,
        color: bool,
        mut drawn: Option<(usize, &mut Vec<Drawn>)>,
        positions: (usize, &mut Vec<super::provenance::Run>),
        recipe: &mut R,
        row_limit: Option<usize>,
    ) -> Vec<String> {
        let (base, mapped) = positions;
        mapped.clear();
        if row_limit == Some(0) {
            return Vec::new();
        }
        self.source_runs.clear();
        self.content_runs.clear();
        let original_source = source;
        let line_len = source.len();
        let source = comma_unescape(source);
        let source = source.as_ref();
        // A comma the unescape dropped comes before every link.
        let unescaped = line_len - source.len();
        let trimmed = source.trim_start();
        let marker = trimmed.chars().next().unwrap_or(' ');
        let marker_len = trimmed.chars().take_while(|ch| *ch == marker).count();
        let is_fence = self.markdown && matches!(marker, '`' | '~') && marker_len >= 3;
        let closes_fence = is_fence
            && self.fence.is_some_and(|(open, len)| {
                open == marker && marker_len >= len && trimmed[marker_len..].trim().is_empty()
            });
        let opens_fence = is_fence && self.fence.is_none();
        let (display, links) = block_link_labels::<MAPPED>(source, &mut self.display_runs);
        if MAPPED {
            let lead = source.len() - source.trim_start().len();
            let original = [
                super::provenance::Run {
                    kind: super::provenance::Kind::Copied,
                    rendered: 0..lead,
                    source: base..base + lead,
                },
                super::provenance::Run {
                    kind: super::provenance::Kind::Hidden,
                    rendered: lead..lead,
                    source: base + lead..base + lead + unescaped,
                },
                super::provenance::Run {
                    kind: super::provenance::Kind::Copied,
                    rendered: lead..source.len(),
                    source: base + lead + unescaped..base + line_len,
                },
            ];
            // Empty transform partitions are placeholders, not preserved
            // blank-content anchors. Only the row writer emits that proof.
            let first = usize::from(lead == 0);
            let last = original.len() - usize::from(lead == source.len());
            super::provenance::compose(
                &mut self.source_runs,
                &self.display_runs,
                &original[first..last],
            );
        }
        let source = display.as_ref();
        recipe.admit(source, &self.source_runs, original_source, base);
        let targets = color.then(|| literal_target_ranges(source));
        let segments = if self.fence.is_some() && !closes_fence {
            self.fenced_highlighter
                .as_mut()
                .or(self.highlighter.as_mut())
        } else {
            self.highlighter.as_mut()
        }
        .and_then(|(highlighter, set)| highlighter.highlight_line(source, set).ok());
        if closes_fence {
            self.fence = None;
            self.fenced_highlighter = None;
        } else if opens_fence {
            self.fence = Some((marker, marker_len));
            let language = trimmed[marker_len..]
                .split_whitespace()
                .next()
                .unwrap_or("");
            // Only the highlighting path colours a fence: the render on the
            // UI thread has no block highlighter and draws it plain.
            self.fenced_highlighter = (!language.is_empty() && self.highlighter.is_some())
                .then(|| block_highlighter(language, self.theme));
        }
        let mut rows = Vec::new();
        let mut written = 0;
        let mut content = String::new();
        let mut columns = 0;
        let mut active = None;
        let mut target_active = false;
        let mut target_cursor = 0;
        let mut link_active = false;
        let mut link_continuation = false;
        let mut link_cursor = 0;
        let mut byte_offset = 0;
        let capacity = self.width.saturating_sub(4).max(1);
        let plain = [(syntect::highlighting::Style::default(), source)];
        for (style, text) in segments.as_deref().unwrap_or(&plain) {
            let mut rest: &str = text;
            while !rest.is_empty() {
                // A glyph is its first character and the characters that join it.
                let glyph = &rest[..glyph_len(rest)];
                rest = &rest[glyph.len()..];
                let ch = glyph.chars().next().unwrap_or(' ');
                while targets
                    .as_ref()
                    .and_then(|ranges| ranges.get(target_cursor))
                    .is_some_and(|(_, end)| *end <= byte_offset)
                {
                    target_cursor += 1;
                }
                let is_target = targets
                    .as_ref()
                    .and_then(|ranges| ranges.get(target_cursor))
                    .is_some_and(|(start, end)| *start <= byte_offset && byte_offset < *end);
                while links
                    .get(link_cursor)
                    .is_some_and(|((_, end), _)| *end <= byte_offset)
                {
                    link_cursor += 1;
                }
                let is_link = links
                    .get(link_cursor)
                    .is_some_and(|((start, end), _)| *start <= byte_offset && byte_offset < *end);
                let spaces = if ch == '\t' {
                    pere_text::tab_width(columns)
                } else {
                    0
                };
                for _ in 0..spaces.max(1) {
                    let shown = if spaces > 0 { " " } else { glyph };
                    let char_width = if shown.len() == ch.len_utf8() {
                        shown
                            .chars()
                            .next()
                            .and_then(|shown| shown.width())
                            .unwrap_or(0)
                    } else {
                        visible_width(shown)
                    };
                    if columns + char_width > capacity && columns > 0 {
                        let row = self.content_row_mapped::<MAPPED, _>(
                            &content,
                            columns,
                            color,
                            written,
                            mapped,
                            original_source,
                            base,
                            recipe,
                        );
                        written += row.len();
                        self.content_runs.clear();
                        rows.push(row);
                        if row_limit.is_some_and(|limit| rows.len() >= limit) {
                            return rows;
                        }
                        content.clear();
                        if color {
                            super::provenance::appearance_if::<MAPPED>(
                                &mut content,
                                &mut self.content_runs,
                                self.resolved.face(faces::LINE_WRAP_CONTINUATION).ansi,
                            );
                        }
                        super::provenance::decoration_if::<MAPPED>(
                            &mut content,
                            &mut self.content_runs,
                            "↪",
                        );
                        if color {
                            super::provenance::appearance_if::<MAPPED>(
                                &mut content,
                                &mut self.content_runs,
                                "\x1b[39m",
                            );
                        }
                        // If the row breaks on its separating source space,
                        // that copied space supplies the gap after the sigil.
                        // Keeping it as content preserves source correspondence.
                        let source_space = super::source_space_supplies_wrap_separator(ch, spaces);
                        if !source_space {
                            super::provenance::decoration_if::<MAPPED>(
                                &mut content,
                                &mut self.content_runs,
                                " ",
                            );
                        }
                        columns = 1 + usize::from(!source_space);
                        active = None;
                        target_active = false;
                        link_active = false;
                        link_continuation = is_link;
                    }
                    if color {
                        if is_link {
                            if !link_active {
                                super::provenance::appearance_if::<MAPPED>(
                                    &mut content,
                                    &mut self.content_runs,
                                    if link_continuation {
                                        self.resolved.link_continuation()
                                    } else {
                                        self.resolved.face(faces::LINK).ansi
                                    },
                                );
                                if let (false, Some((offset, drawn))) =
                                    (link_continuation, drawn.as_mut())
                                {
                                    let (_, (from, to)) = links[link_cursor];
                                    let base = *offset + unescaped;
                                    drawn.push(Drawn::link(base + from, base + to));
                                }
                                link_active = true;
                                link_continuation = false;
                                target_active = false;
                            }
                        } else if is_target {
                            if !target_active {
                                super::provenance::appearance_if::<MAPPED>(
                                    &mut content,
                                    &mut self.content_runs,
                                    self.resolved.face(ORG_TARGET_COLOR).ansi,
                                );
                                target_active = true;
                            }
                        } else if link_active
                            || target_active
                            || (segments.is_some() && active != Some(style.foreground))
                        {
                            if link_active {
                                super::provenance::appearance_if::<MAPPED>(
                                    &mut content,
                                    &mut self.content_runs,
                                    "\x1b[0m",
                                );
                                link_active = false;
                                active = None;
                            }
                            if segments.is_some() {
                                let Color { r, g, b, .. } = style.foreground;
                                super::provenance::appearance_if::<MAPPED>(
                                    &mut content,
                                    &mut self.content_runs,
                                    &format!("\x1b[38;2;{r};{g};{b}m"),
                                );
                                active = Some(style.foreground);
                            } else {
                                super::provenance::appearance_if::<MAPPED>(
                                    &mut content,
                                    &mut self.content_runs,
                                    "\x1b[39m",
                                );
                            }
                            target_active = false;
                        }
                    }
                    let proof_start = self.content_runs.len();
                    if MAPPED {
                        let copy = super::provenance::Run {
                            kind: if spaces > 0 {
                                super::provenance::Kind::Replacement
                            } else {
                                super::provenance::Kind::Copied
                            },
                            rendered: content.len()..content.len() + shown.len(),
                            source: byte_offset..byte_offset + glyph.len(),
                        };
                        super::provenance::compose_classified(
                            &mut self.content_runs,
                            &[copy],
                            &self.source_runs,
                        );
                    }
                    recipe.glyph(
                        super::provenance::Run {
                            kind: if spaces > 0 {
                                super::provenance::Kind::Replacement
                            } else {
                                super::provenance::Kind::Copied
                            },
                            rendered: content.len()..content.len() + shown.len(),
                            source: byte_offset..byte_offset + glyph.len(),
                        },
                        &self.content_runs[proof_start..],
                    );
                    content.push_str(shown);
                    columns += char_width;
                }
                byte_offset += glyph.len();
            }
        }
        let row = self.content_row_mapped::<MAPPED, _>(
            &content,
            columns,
            color,
            written,
            mapped,
            original_source,
            base,
            recipe,
        );

        rows.push(row);
        rows
    }

    #[allow(clippy::too_many_arguments)] // Existing row geometry and immutable source-proof domain.
    fn content_row_mapped<const MAPPED: bool, R: BlockRecipe>(
        &self,
        content: &str,
        columns: usize,
        color: bool,
        written: usize,
        mapped: &mut Vec<super::provenance::Run>,
        source: &str,
        base: usize,
        recipe: &mut R,
    ) -> String {
        let first = mapped.len();
        let mut out = String::new();
        if color {
            super::provenance::appearance_if::<MAPPED>(
                &mut out,
                mapped,
                self.resolved.face(FRAME_BG).ansi,
            );
            super::provenance::appearance_if::<MAPPED>(
                &mut out,
                mapped,
                self.resolved.face(FRAME_COLOR).ansi,
            );
        }
        super::provenance::decoration_if::<MAPPED>(&mut out, mapped, "│");
        if color {
            super::provenance::appearance_if::<MAPPED>(&mut out, mapped, "\x1b[0m");
            super::provenance::appearance_if::<MAPPED>(
                &mut out,
                mapped,
                self.resolved.face(FRAME_BG).ansi,
            );
        }
        super::provenance::decoration_if::<MAPPED>(&mut out, mapped, " ");
        if MAPPED && source.is_empty() && content.is_empty() {
            super::provenance::blank_if::<true>(mapped, out.len(), base..base);
        }
        if MAPPED {
            super::provenance::compose_classified(
                mapped,
                &[super::provenance::Run {
                    kind: super::provenance::Kind::Copied,
                    rendered: out.len()..out.len() + content.len(),
                    source: 0..content.len(),
                }],
                &self.content_runs,
            );
        }
        if source.is_empty() && content.is_empty() {
            recipe.glyph(
                super::provenance::Run {
                    kind: super::provenance::Kind::Copied,
                    rendered: 0..0,
                    source: 0..0,
                },
                &[],
            );
        }
        recipe.row(content.len(), written + out.len());
        out.push_str(content);
        if color {
            super::provenance::appearance_if::<MAPPED>(&mut out, mapped, "\x1b[0m");
            super::provenance::appearance_if::<MAPPED>(
                &mut out,
                mapped,
                self.resolved.face(FRAME_BG).ansi,
            );
        }
        super::provenance::decoration_spaces_if::<MAPPED>(
            &mut out,
            mapped,
            self.width.saturating_sub(columns + 3),
        );
        if color {
            super::provenance::appearance_if::<MAPPED>(
                &mut out,
                mapped,
                self.resolved.face(FRAME_COLOR).ansi,
            );
        }
        super::provenance::decoration_if::<MAPPED>(&mut out, mapped, "│");
        if color {
            super::provenance::appearance_if::<MAPPED>(&mut out, mapped, "\x1b[0m");
        }
        if MAPPED {
            let accepted =
                super::conversion::Conversion::validates(&out, &mapped[first..], source, base);
            recipe.finish_row(
                accepted,
                written..written + out.len(),
                mapped[first..].iter().any(|run| run.kind.has_source()),
            );
            if !accepted {
                mapped.truncate(first);
            }
            for run in &mut mapped[first..] {
                run.rendered.start += written;
                run.rendered.end += written;
            }
        }
        out
    }
}

pub(crate) struct CodeHighlightCache {
    rows: Vec<String>,
    indent: String,
    kind: String,
    label: String,
    qualifier: String,
    render_width: usize,
    span: CodeBlockSpan,
    /// The theme captured by the render that owns these rows.
    theme: &'static faces::ResolvedTheme,
    result: Option<crate::worker::WorkerJob<Vec<String>>>,
    finished: bool,
    #[cfg(test)]
    line_gate: Option<Box<dyn FnOnce() + Send>>,
    #[cfg(test)]
    final_gate: Option<Box<dyn FnOnce() + Send>>,
    #[cfg(test)]
    expired: bool,
    #[cfg(test)]
    test_bound: Option<usize>,
}

impl CodeHighlightCache {
    /// Ceiling on the source copy and retained row capacities while the job
    /// runs, including the old border. Overflow makes speculative work ineligible.
    pub(crate) fn declared_bound(span: CodeBlockSpan, width: usize) -> Option<usize> {
        let bytes = span.end_byte.checked_sub(span.start_byte)?;
        let rows = span.end_row.checked_sub(span.start_row)?;
        let row_allowance = width
            .checked_mul(8)?
            .checked_add(span.indent)?
            .checked_add(512)?;
        bytes.checked_mul(128)?.checked_add(
            rows.checked_add(2)?
                .checked_mul(row_allowance.checked_add(std::mem::size_of::<String>())?)?,
        )
    }

    #[cfg(test)]
    pub(crate) fn new(source: &str, span: CodeBlockSpan, render_width: usize) -> Self {
        Self::new_in(source, span, render_width, faces::current())
    }

    pub(crate) fn new_in(
        source: &str,
        span: CodeBlockSpan,
        render_width: usize,
        theme: &'static faces::ResolvedTheme,
    ) -> Self {
        let raw = &source[span.start_byte..span.end_byte];
        let header_len = raw.find('\n').map_or(raw.len(), |index| index + 1);
        let kind = raw[..header_len]
            .split_whitespace()
            .next()
            .and_then(|token| super::strip_prefix_ascii_ci(token, crate::org_scan::BLOCK_BEGIN))
            .unwrap_or("src")
            .to_ascii_lowercase();
        let qualifier = raw[..header_len]
            .split_whitespace()
            .nth(1)
            .unwrap_or("text");
        let label = if matches!(kind.as_str(), "src" | "export") {
            qualifier.to_owned()
        } else {
            format!("{kind} {qualifier}")
        };
        let block = CodeBlock::new_in(
            &kind,
            &label,
            None,
            render_width.saturating_sub(span.indent),
            true,
            theme,
        );
        let indent = " ".repeat(span.indent);
        let rows = vec![format!("{indent}{}", block.border(true, true))];
        Self {
            rows,
            indent,
            kind,
            label,
            qualifier: qualifier.to_owned(),
            render_width: render_width.saturating_sub(span.indent),
            span,
            theme,
            result: None,
            finished: false,
            #[cfg(test)]
            line_gate: None,
            #[cfg(test)]
            final_gate: None,
            #[cfg(test)]
            expired: false,
            #[cfg(test)]
            test_bound: None,
        }
    }

    /// This cache for `span`, a block of a new render of the same text at
    /// `render_width`, when it highlights the same block at the same width;
    /// `None` drops it. Its rows depend on the block's bytes, indent and
    /// width, not on the row the block starts at, so a fold elsewhere, or
    /// of another block, keeps them.
    pub(crate) fn moved(mut self, span: CodeBlockSpan, render_width: usize) -> Option<Self> {
        let same = self.span.start_byte == span.start_byte
            && self.span.end_byte == span.end_byte
            && self.span.indent == span.indent
            && self.span.end_row - self.span.start_row == span.end_row - span.start_row
            && self.render_width == render_width.saturating_sub(span.indent);
        same.then(|| {
            self.span = span;
            self
        })
    }

    /// The byte where the block's `#+begin_` line starts.
    pub(crate) fn start_byte(&self) -> usize {
        self.span.start_byte
    }

    fn spawn_highlight(
        speculative: bool,
        work: impl FnOnce(&crate::worker::WorkerPermit) -> Result<Vec<String>, String> + Send + 'static,
        #[cfg(test)] expired: bool,
    ) -> crate::worker::WorkerJob<Vec<String>> {
        #[cfg(test)]
        if expired {
            return crate::worker::WorkerJob::spawn_with_deadline(
                "highlight-block",
                std::time::Duration::ZERO,
                work,
            );
        }
        let notify = || crate::wake::result_ready_for(crate::wake::SOURCE_RESULTS);
        if speculative {
            crate::worker::WorkerJob::spawn_low_priority_waking_with(
                "highlight-block",
                notify,
                work,
            )
        } else {
            crate::worker::WorkerJob::spawn_waking_with("highlight-block", notify, work)
        }
    }

    pub(crate) fn line(&mut self, source: &str, row: usize) -> Option<&str> {
        self.line_with_priority(source, row, false)
    }

    pub(crate) fn line_with_priority(
        &mut self,
        source: &str,
        row: usize,
        speculative: bool,
    ) -> Option<&str> {
        if self.result.is_none() && !self.finished && row >= self.rows.len() {
            let raw = source[self.span.start_byte..self.span.end_byte].to_owned();
            let bound = Self::declared_bound(
                self.span,
                self.render_width.saturating_add(self.span.indent),
            );
            #[cfg(test)]
            let bound = self.test_bound.or(bound);
            let Some(bound) = bound else {
                self.finished = true;
                return self.rows.get(row).map(String::as_str);
            };
            let old_rows = self
                .rows
                .capacity()
                .saturating_mul(std::mem::size_of::<String>())
                .saturating_add(self.rows.iter().map(String::capacity).sum::<usize>());
            let initial = raw.capacity().saturating_add(old_rows);
            if initial > bound {
                self.finished = true;
                return self.rows.get(row).map(String::as_str);
            }
            let qualifier = self.qualifier.clone();
            let kind = self.kind.clone();
            let label = self.label.clone();
            let indent = self.indent.clone();
            let width = self.render_width;
            let row_limit = self.span.end_row - self.span.start_row;
            let theme = self.theme;
            #[cfg(test)]
            let mut line_gate = self.line_gate.take();
            #[cfg(test)]
            let final_gate = self.final_gate.take();
            let work = move |permit: &crate::worker::WorkerPermit| {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    permit.check()?;
                    let mut block =
                        CodeBlock::with_syntax(&kind, &label, Some(&qualifier), width, true, theme);
                    let mut rows = Vec::with_capacity(row_limit.max(1));
                    let mut row_bytes = 0usize;
                    let admit = |rows: &mut Vec<String>, bytes: &mut usize, row: String| {
                        let next = bytes
                            .checked_add(row.capacity())
                            .and_then(|n| n.checked_add(initial))
                            .and_then(|n| {
                                n.checked_add(
                                    rows.capacity().checked_mul(std::mem::size_of::<String>())?,
                                )
                            })
                            .filter(|n| *n <= bound)
                            .ok_or_else(|| "Code highlight byte bound exceeded".to_owned())?;
                        *bytes = next - initial - rows.capacity() * std::mem::size_of::<String>();
                        rows.push(row);
                        Ok::<(), String>(())
                    };
                    admit(
                        &mut rows,
                        &mut row_bytes,
                        format!("{indent}{}", block.border(true, true)),
                    )?;
                    let header_len = raw.find('\n').map_or(raw.len(), |index| index + 1);
                    let mut next_byte = header_len;
                    while next_byte < raw.len() && rows.len() < row_limit {
                        #[cfg(test)]
                        if let Some(gate) = line_gate.take() {
                            gate();
                        }
                        permit.check()?;
                        let rest = &raw[next_byte..];
                        let raw_len = rest.find('\n').map_or(rest.len(), |index| index + 1);
                        let line = rest[..raw_len].trim_end_matches(['\r', '\n']);
                        if line.trim().eq_ignore_ascii_case(&block.end_marker) {
                            admit(
                                &mut rows,
                                &mut row_bytes,
                                format!("{indent}{}", block.border(false, true)),
                            )?;
                        } else {
                            for visual in
                                block.content(line, true, None, Some(row_limit - rows.len()))
                            {
                                admit(&mut rows, &mut row_bytes, format!("{indent}{visual}"))?;
                            }
                        }
                        next_byte += raw_len;
                    }
                    #[cfg(test)]
                    if let Some(gate) = final_gate {
                        gate();
                    }
                    permit.check()?;
                    Ok(rows)
                }))
                .map_err(|_| "Syntax highlighting failed; showing plain text".to_owned())?
            };
            let job = Self::spawn_highlight(
                speculative,
                work,
                #[cfg(test)]
                self.expired,
            );
            self.result = Some(job);
        }
        self.poll();
        debug_assert!(self.rows.len() <= self.span.end_row - self.span.start_row);
        self.rows.get(row).map(String::as_str)
    }

    pub(crate) fn poll(&mut self) -> bool {
        let Some(result) = self
            .result
            .as_ref()
            .and_then(crate::worker::WorkerJob::poll)
        else {
            return false;
        };
        self.result = None;
        self.finished = true;
        if let Ok(rows) = result {
            self.rows = rows;
            true
        } else {
            false
        }
    }

    pub(crate) fn waiting(&self) -> bool {
        self.result.is_some()
    }
}

#[cfg(test)]
mod tests;
