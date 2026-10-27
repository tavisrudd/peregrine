//! Source and example blocks inside Org and Markdown: syntax highlighting
//! through bat's grammars, the block frame, and the background highlight
//! cache the viewer fills off the UI thread.

use super::{
    glyph_len, org_link_close, visible_width, CodeBlockSpan, Drawn, FRAME_BG, FRAME_COLOR,
    ORG_TARGET_COLOR,
};
use crate::tui::faces::{self, SyntaxTheme};
use std::borrow::Cow;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc, Once, OnceLock,
};
use syntect::{
    easy::HighlightLines,
    highlighting::{Color, Theme, ThemeSet},
    parsing::SyntaxSet,
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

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
        SyntaxTheme::theme,
    )
}

pub(crate) fn install_worker_panic_hook() {
    static INSTALLED: Once = Once::new();
    INSTALLED.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if crate::worker::current_thread_name()
                .as_deref()
                .is_some_and(is_expected_worker_panic)
            {
                return;
            }
            previous(info);
        }));
    });
}

/// Highlight workers catch their own panics (bat grammars can panic on valid
/// input) and fall back to plain text, so their panics are not reported.
pub(crate) fn is_expected_worker_panic(thread_name: &str) -> bool {
    thread_name.starts_with("ov-highlight-")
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
    highlighter: Option<HighlightLines<'static>>,
    markdown: bool,
    fence: Option<(char, usize)>,
    fenced_highlighter: Option<HighlightLines<'static>>,
    /// The colours of this block and of the blocks fenced inside it.
    theme: &'static Theme,
    display_runs: Vec<super::provenance::Run>,
    source_runs: Vec<super::provenance::Run>,
    content_runs: Vec<super::provenance::Run>,
}

fn block_highlighter(language: &str, theme: &'static Theme) -> HighlightLines<'static> {
    let syntaxes = syntax_set();
    let syntax = syntaxes
        .find_syntax_by_extension(syntax_extension(language))
        .or_else(|| syntaxes.find_syntax_by_token(language))
        .unwrap_or_else(|| syntaxes.find_syntax_plain_text());
    HighlightLines::new(syntax, theme)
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
        let label_source = label.as_ptr() as usize - source.as_ptr() as usize;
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
        let kind = opener.trim_start().get(8..)?.split_whitespace().next()?;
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
                if start <= at && at < start + field.len() {
                    if let Some(original) =
                        field.get(at - start..).and_then(|rest| rest.chars().next())
                    {
                        if ch == original || ch.eq_ignore_ascii_case(&original) {
                            let source =
                                base + (field.as_ptr() as usize - opener.as_ptr() as usize) + at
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
                    }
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
    pub(crate) fn new(
        kind: &str,
        label: &str,
        syntax_language: Option<&str>,
        available_width: usize,
        color: bool,
    ) -> Self {
        Self::with_syntax(
            kind,
            label,
            syntax_language,
            available_width,
            color,
            faces::settings().syntax_theme,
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
        syntax: Option<SyntaxTheme>,
    ) -> Self {
        let theme = block_theme(syntax);
        let highlighter = syntax_language
            .filter(|_| color)
            .map(|language| block_highlighter(language, theme));
        Self {
            label: label.to_owned(),
            end_marker: format!("#+end_{kind}"),
            width: available_width.max(8),
            highlighter,
            markdown: syntax_language.is_some_and(|lang| matches!(lang, "md" | "markdown")),
            fence: None,
            fenced_highlighter: None,
            theme,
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
            super::provenance::appearance_if::<MAPPED>(&mut out, runs, FRAME_BG.ansi);
            super::provenance::appearance_if::<MAPPED>(&mut out, runs, FRAME_COLOR.ansi);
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
            let end = label
                .char_indices()
                .nth(self.width.saturating_sub(4))
                .map_or(label.len(), |(at, _)| at);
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
    ) -> Vec<String> {
        self.content_mapped::<false>(source, color, drawn, (0, &mut Vec::new()), None)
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
    ) -> Vec<String> {
        let (base, mapped) = positions;
        mapped.clear();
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
        .and_then(|highlighter| highlighter.highlight_line(source, syntax_set()).ok());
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
                let spaces = if ch == '\t' { 4 - columns % 4 } else { 0 };
                for _ in 0..spaces.max(1) {
                    let shown = if spaces > 0 { " " } else { glyph };
                    let char_width = if shown.len() == ch.len_utf8() {
                        shown
                            .chars()
                            .next()
                            .and_then(|shown| shown.width())
                            .unwrap_or(0)
                    } else {
                        UnicodeWidthStr::width(shown)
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
                        content.clear();
                        if color {
                            super::provenance::appearance_if::<MAPPED>(
                                &mut content,
                                &mut self.content_runs,
                                faces::LINE_WRAP_CONTINUATION.ansi,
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
                                        faces::link_continuation()
                                    } else {
                                        faces::LINK.ansi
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
                                    ORG_TARGET_COLOR.ansi,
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
            super::provenance::appearance_if::<MAPPED>(&mut out, mapped, FRAME_BG.ansi);
            super::provenance::appearance_if::<MAPPED>(&mut out, mapped, FRAME_COLOR.ansi);
        }
        super::provenance::decoration_if::<MAPPED>(&mut out, mapped, "│");
        if color {
            super::provenance::appearance_if::<MAPPED>(&mut out, mapped, "\x1b[0m");
            super::provenance::appearance_if::<MAPPED>(&mut out, mapped, FRAME_BG.ansi);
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
            super::provenance::appearance_if::<MAPPED>(&mut out, mapped, FRAME_BG.ansi);
        }
        super::provenance::decoration_spaces_if::<MAPPED>(
            &mut out,
            mapped,
            self.width.saturating_sub(columns + 3),
        );
        if color {
            super::provenance::appearance_if::<MAPPED>(&mut out, mapped, FRAME_COLOR.ansi);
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
    /// The syntax theme when the cache was made; a theme change makes a new
    /// cache (the view renders again for the new generation).
    syntax: Option<SyntaxTheme>,
    result: Option<crate::worker::UiReceiver<Result<Vec<String>, String>>>,
    cancelled: Arc<AtomicBool>,
    finished: bool,
}

impl CodeHighlightCache {
    pub(crate) fn new(source: &str, span: CodeBlockSpan, render_width: usize) -> Self {
        let raw = &source[span.start_byte..span.end_byte];
        let header_len = raw.find('\n').map_or(raw.len(), |index| index + 1);
        let kind = raw[..header_len]
            .split_whitespace()
            .next()
            .and_then(|token| token.get(8..))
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
        let block = CodeBlock::new(
            &kind,
            &label,
            None,
            render_width.saturating_sub(span.indent),
            true,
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
            syntax: faces::settings().syntax_theme,
            result: None,
            cancelled: Arc::new(AtomicBool::new(false)),
            finished: false,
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

    pub(crate) fn line(&mut self, source: &str, row: usize) -> Option<&str> {
        if self.result.is_none() && !self.finished && row >= self.rows.len() {
            let (tx, rx) = crate::worker::ui_channel(crate::wake::SOURCE_RESULTS);
            let raw = source[self.span.start_byte..self.span.end_byte].to_owned();
            let qualifier = self.qualifier.clone();
            let kind = self.kind.clone();
            let label = self.label.clone();
            let indent = self.indent.clone();
            let width = self.render_width;
            let syntax = self.syntax;
            let cancelled = Arc::clone(&self.cancelled);
            let started = crate::worker::try_spawn_named("ov-highlight-block", move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let mut block = CodeBlock::with_syntax(
                        &kind,
                        &label,
                        Some(&qualifier),
                        width,
                        true,
                        syntax,
                    );
                    let mut rows = vec![format!("{indent}{}", block.border(true, true))];
                    let header_len = raw.find('\n').map_or(raw.len(), |index| index + 1);
                    let mut next_byte = header_len;
                    while next_byte < raw.len() && !cancelled.load(Ordering::Relaxed) {
                        let rest = &raw[next_byte..];
                        let raw_len = rest.find('\n').map_or(rest.len(), |index| index + 1);
                        let line = rest[..raw_len].trim_end_matches(['\r', '\n']);
                        if line.trim().eq_ignore_ascii_case(&block.end_marker) {
                            rows.push(format!("{indent}{}", block.border(false, true)));
                        } else {
                            rows.extend(
                                block
                                    .content(line, true, None)
                                    .into_iter()
                                    .map(|visual| format!("{indent}{visual}")),
                            );
                        }
                        next_byte += raw_len;
                    }
                    rows
                }))
                .map_err(|_| "Syntax highlighting failed; showing plain text".to_owned());
                if !cancelled.load(Ordering::Relaxed) {
                    let _ = tx.publish(result);
                }
            });
            if started.is_ok() {
                self.result = Some(rx);
            } else {
                self.finished = true;
            }
        }
        self.poll();
        debug_assert!(self.rows.len() <= self.span.end_row - self.span.start_row);
        self.rows.get(row).map(String::as_str)
    }

    pub(crate) fn poll(&mut self) -> bool {
        let Some(receiver) = &self.result else {
            return false;
        };
        match receiver.try_recv() {
            Ok(Ok(rows)) => {
                self.rows = rows;
                self.result = None;
                self.finished = true;
                true
            }
            Ok(Err(_)) => {
                self.result = None;
                self.finished = true;
                false
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.result = None;
                self.finished = true;
                false
            }
            Err(mpsc::TryRecvError::Empty) => false,
        }
    }

    pub(crate) fn waiting(&self) -> bool {
        self.result.is_some()
    }
}

impl Drop for CodeHighlightCache {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::faces;

    const BLOCK: &str = "#+begin_src rust\nfn main() { let answer = \"forty-two\"; }\n#+end_src\n";

    /// The foreground sequences of `row`, in order.
    fn foregrounds(row: &str) -> Vec<&str> {
        row.match_indices("\x1b[38;2;")
            .map(|(at, _)| &row[at..at + row[at..].find('m').unwrap()])
            .collect()
    }

    fn content_row(color: bool) -> String {
        CodeBlock::new("src", "rust", Some("rust"), 60, color)
            .content("fn main() { let answer = \"forty-two\"; }", color, None)
            .remove(0)
    }

    /// The block's content row from the background cache, which highlights
    /// on a pool thread.
    fn cached_row() -> String {
        let span = CodeBlockSpan {
            start_row: 0,
            end_row: 3,
            start_byte: 0,
            end_byte: BLOCK.len(),
            indent: 0,
        };
        let mut cache = CodeHighlightCache::new(BLOCK, span, 60);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while cache.line(BLOCK, 1).is_none() || cache.waiting() {
            assert!(std::time::Instant::now() < deadline, "no highlighted rows");
            std::thread::yield_now();
        }
        cache.line(BLOCK, 1).unwrap().to_owned()
    }

    #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
    #[test]
    fn code_block_result_rings_the_session_doorbell() {
        let wake = crate::wake::UiWake::new().unwrap();
        let before = wake.notifier.publications();
        let row = cached_row();
        assert!(row.contains("main"));
        // The successful result, including a parked document's result, must
        // wake collection without another key or a periodic polling timeout.
        assert!(wake.poll(std::time::Duration::from_secs(5)).unwrap());
        assert!(wake.notifier.publications() > before);
        assert_ne!(wake.notifier.worker_bits() & crate::wake::SOURCE_RESULTS, 0);
    }

    #[test]
    fn framed_block_rows_classify_labels_tabs_unescape_and_highlight() {
        use crate::render::{conversion::Conversion, provenance::Kind};
        for width in [54, 18, 8] {
            for color in [false, true] {
                for highlight in [false, true] {
                    let opener = "#+begin_src rust";
                    let mut block = CodeBlock::new("src", "rust", Some("rust"), width, highlight);
                    let mut runs = Vec::new();
                    let header = block.border_mapped::<true>(
                        true,
                        color,
                        Some((opener, 7)),
                        &mut runs,
                        None,
                    );
                    assert!(Conversion::validates(&header, &runs, opener, 7));
                    assert!(runs
                        .iter()
                        .any(|run| run.kind == Kind::Copied && run.source.start == 19));
                    for omitted in 0..runs.len() {
                        let mut incomplete = runs.clone();
                        incomplete.remove(omitted);
                        assert!(!Conversion::validates(&header, &incomplete, opener, 7));
                    }
                    for source in [",* copied", "fn main() {\tlet value = 1; }", ""] {
                        let rows =
                            block.content_mapped::<true>(source, color, None, (7, &mut runs), None);
                        let text = rows.concat();
                        assert!(Conversion::validates(&text, &runs, source, 7), "width={width}, color={color}, highlight={highlight}, source={source:?}");
                        assert!(runs
                            .iter()
                            .filter(|run| run.kind == Kind::Copied)
                            .all(|run| text.get(run.rendered.clone())
                                == source.get(run.source.start - 7..run.source.end - 7)));
                        if !source.is_empty() {
                            assert!(
                                runs.iter().all(|run| {
                                    run.kind != Kind::Copied || !run.rendered.is_empty()
                                }),
                                "transform placeholders cannot become blank-content anchors"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn framed_empty_content_proof_is_ordered_at_its_painted_boundary() {
        use crate::render::provenance::{self, Kind, Run};
        for color in [false, true] {
            let mut block = CodeBlock::new("example", "example", None, 18, false);
            let mut runs = Vec::new();
            let rows = block.content_mapped::<true>("", color, None, (23, &mut runs), None);
            let row = &rows[0];
            assert!(runs
                .windows(2)
                .all(|pair| pair[0].rendered.start <= pair[1].rendered.start
                    && pair[0].rendered.end <= pair[1].rendered.end));
            let blank = runs
                .iter()
                .find(|run| run.kind == Kind::Copied && run.rendered.is_empty())
                .unwrap();
            assert_eq!(blank.source, 23..23);
            let prefix = if color {
                FRAME_BG.ansi.len() * 2 + FRAME_COLOR.ansi.len() + "│\x1b[0m ".len()
            } else {
                "│ ".len()
            };
            assert_eq!(blank.rendered, prefix..prefix);
            let mut composed = Vec::new();
            provenance::compose_classified(
                &mut composed,
                &[Run {
                    kind: Kind::Copied,
                    rendered: 5..5 + row.len(),
                    source: 0..row.len(),
                }],
                &runs,
            );
            assert!(composed.iter().any(|run| run.kind == Kind::Copied
                && run.rendered == (5 + prefix..5 + prefix)
                && run.source == (23..23)));
        }
    }

    #[test]
    fn warm_classified_frame_admission_has_no_allocations() {
        use crate::render::conversion::Conversion;
        let block = CodeBlock::new("example", "example", None, 54, false);
        let opener = "#+begin_example";
        let mut runs = Vec::new();
        let text = block.border_mapped::<true>(true, true, Some((opener, 0)), &mut runs, None);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..32 {
                assert!(Conversion::validates(&text, &runs, opener, 0));
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn block_recipe_replays_raw_source_oracle_across_widths() {
        use crate::render::conversion::{Facts, Joined, Layout, Policy};
        let facts = Arc::new(Facts::default());
        let mut joined = Joined::default();
        joined.configure(
            Some(facts),
            41,
            Policy {
                theme: 0,
                plain: false,
                color: true,
                markers: false,
            },
        );
        for width in [100, 54, 18] {
            for color in [false, true] {
                let mut block = CodeBlock::new("src", "markdown", Some("markdown"), width, true);
                for source in [
                ",* 界 e\u{301} [[file:target][long label]]\tmore repeated words repeated words",
                "",
                "```rust",
                "let x = 1;\t// 界",
                "```",
            ] {
                let mut layout = Layout::default();
                let mut recipe_runs = Vec::new();
                let mut runs = Vec::new();
                let rows = block.content_mapped::<true>(
                    source,
                    color,
                    None,
                    (7, &mut runs),
                    Some((&mut joined, &mut layout, &mut recipe_runs)),
                );
                let text = rows.concat();
                assert!(crate::render::conversion::Conversion::validates(
                    &text, &runs, source, 7
                ));
                let mut replay = Vec::new();
                layout.positions_window(0..text.len(), &mut replay);
                let expected: Vec<_> = runs
                    .iter()
                    .filter(|run| run.kind.has_source())
                    .cloned()
                    .collect();
                assert_eq!(replay, expected, "width {width}, source {source:?}");
                let mut offset = 0;
                for row in &rows {
                    let mut row_replay = Vec::new();
                    assert!(layout.replay_window(offset..offset + row.len(), &mut row_replay));
                    let mut row_expected = Vec::new();
                    crate::render::provenance::compose(
                        &mut row_expected,
                        &[crate::render::provenance::Run {
                            kind: crate::render::provenance::Kind::Copied,
                            rendered: offset..offset + row.len(),
                            source: offset..offset + row.len(),
                        }],
                        &runs,
                    );
                    row_expected.retain(|run| run.kind.has_source());
                    assert_eq!(row_replay, row_expected);
                    offset += row.len();
                }
                let mut absent = Vec::new();
                assert!(!layout.replay_window(text.len()..text.len() + 1, &mut absent));

                replay.clear();
                layout.positions_window(0..text.len(), &mut replay);
                let (_, allocations) = crate::alloc_count::count_allocations(|| {
                    for _ in 0..32 {
                        replay.clear();
                        layout.positions_window(0..text.len(), &mut replay);
                    }
                });
                assert_eq!(allocations, 0);
            }
            }
            for (opener, label) in [
                ("#+BEGIN_EXAMPLE qualifier", "example qualifier ⤷"),
                (
                    "#+begin_src extraordinarily-long-language",
                    "extraordinarily-long-language",
                ),
            ] {
                let block = CodeBlock::new("example", label, None, width, false);
                let mut layout = Layout::default();
                let mut recipe_runs = Vec::new();
                let mut runs = Vec::new();
                let text = block.border_mapped::<true>(
                    true,
                    false,
                    Some((opener, 0)),
                    &mut runs,
                    Some((&mut joined, &mut layout, &mut recipe_runs)),
                );
                assert!(crate::render::conversion::Conversion::validates(
                    &text, &runs, opener, 0
                ));
                let mut replay = Vec::new();
                layout.positions_window(0..text.len(), &mut replay);
                assert_eq!(
                    replay,
                    runs.into_iter()
                        .filter(|run| run.kind.has_source())
                        .collect::<Vec<_>>()
                );
            }
        }
    }

    #[test]
    fn rejected_block_row_cannot_republish_its_placements() {
        use crate::render::conversion::{Facts, Joined, Layout, Policy};
        let source = "\t界 [[file:target][label]]";
        let mut joined = Joined::default();
        joined.configure(
            Some(Arc::new(Facts::default())),
            0,
            Policy {
                theme: 0,
                plain: false,
                color: false,
                markers: false,
            },
        );
        let mut block = CodeBlock::new("src", "text", None, 18, false);
        let mut layout = Layout::default();
        let mut recipe_runs = Vec::new();
        let checkpoint = layout.checkpoint();
        let mut runs = Vec::new();
        let text = block
            .content_mapped::<true>(
                source,
                false,
                None,
                (0, &mut runs),
                Some((&mut joined, &mut layout, &mut recipe_runs)),
            )
            .concat();
        runs.remove(0);
        assert!(!layout.publish_row::<false>(
            &text,
            &mut runs,
            0..text.len(),
            0,
            checkpoint,
            source
        ));
        let mut replay = Vec::new();
        assert!(!layout.replay_window(0..text.len(), &mut replay));
        assert!(replay.is_empty());
        layout.positions_window(0..text.len(), &mut replay);
        assert!(replay.is_empty());
    }

    #[test]
    fn truncated_header_requires_complete_label_authority() {
        use crate::render::conversion::{Facts, Joined, Layout, Policy};
        let source = "#+begin_src rust";
        let mut joined = Joined::default();
        joined.configure(
            Some(Arc::new(Facts::default())),
            0,
            Policy {
                theme: 0,
                plain: false,
                color: false,
                markers: false,
            },
        );
        let block = CodeBlock::new("src", "rust unknown", None, 8, false);
        let mut layout = Layout::default();
        let mut recipe_runs = Vec::new();
        let mut runs = Vec::new();
        let text = block.border_mapped::<true>(
            true,
            false,
            Some((source, 0)),
            &mut runs,
            Some((&mut joined, &mut layout, &mut recipe_runs)),
        );
        assert!(crate::render::conversion::Conversion::validates(
            &text, &runs, source, 0
        ));
        let mut replay = Vec::new();
        assert!(!layout.replay_window(0..text.len(), &mut replay));
        layout.positions_window(0..text.len(), &mut replay);
        assert!(replay.is_empty());
    }

    #[test]
    fn warm_block_recipe_construction_keeps_reference_allocation_ceiling() {
        use crate::render::conversion::{Facts, Joined, Layout, Policy};
        let source = ",* 界 [[file:target][long label]]\twords words words words words words";
        let mut block = CodeBlock::new("src", "text", None, 18, false);
        let mut joined = Joined::default();
        joined.configure(
            Some(Arc::new(Facts::default())),
            0,
            Policy {
                theme: 0,
                plain: false,
                color: false,
                markers: false,
            },
        );
        let mut layout = Layout::default();
        let mut recipe_runs = Vec::new();
        let mut runs = Vec::new();
        for _ in 0..2 {
            layout.clear();
            block.content_mapped::<true>(
                source,
                false,
                None,
                (0, &mut runs),
                Some((&mut joined, &mut layout, &mut recipe_runs)),
            );
            layout.clear();
            block.border_mapped::<true>(
                true,
                false,
                Some(("#+begin_src text", 0)),
                &mut runs,
                Some((&mut joined, &mut layout, &mut recipe_runs)),
            );
        }
        let (_, reference_allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..8 {
                block.content_mapped::<true>(source, false, None, (0, &mut runs), None);
                block.border_mapped::<true>(
                    true,
                    false,
                    Some(("#+begin_src text", 0)),
                    &mut runs,
                    None,
                );
            }
        });
        let (_, recipe_allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..8 {
                layout.clear();
                block.content_mapped::<true>(
                    source,
                    false,
                    None,
                    (0, &mut runs),
                    Some((&mut joined, &mut layout, &mut recipe_runs)),
                );
                layout.clear();
                block.border_mapped::<true>(
                    true,
                    false,
                    Some(("#+begin_src text", 0)),
                    &mut runs,
                    Some((&mut joined, &mut layout, &mut recipe_runs)),
                );
            }
        });
        assert!(reference_allocations <= 240, "reference construction exceeded its existing allocation ceiling: {reference_allocations}");
        assert_eq!(recipe_allocations, reference_allocations);
    }

    #[test]
    fn block_leases_end_at_dispatch_and_bottom_chrome_has_its_own_row() {
        use crate::render::{
            conversion::{Facts, Joined, Layout, Policy},
            provenance::{Kind, Run},
        };
        let mut block = CodeBlock::new("src", "text", None, 18, false);
        let mut joined = Joined::default();
        joined.configure(
            Some(Arc::new(Facts::default())),
            0,
            Policy {
                theme: 0,
                plain: false,
                color: false,
                markers: false,
            },
        );
        let mut layout = Layout::default();
        let mut recipe_runs = Vec::new();
        let mut runs = Vec::new();
        block.content_mapped::<true>(
            "body",
            false,
            None,
            (0, &mut runs),
            Some((&mut joined, &mut layout, &mut recipe_runs)),
        );
        assert!(!joined.covers_window(
            &[Run {
                kind: Kind::Copied,
                rendered: 0..4,
                source: 0..4
            }],
            0..4
        ));
        assert!(recipe_runs.is_empty());
        layout.clear();
        let border = block.border_mapped::<true>(
            false,
            false,
            None,
            &mut runs,
            Some((&mut joined, &mut layout, &mut recipe_runs)),
        );
        let mut replay = Vec::new();
        assert!(layout.replay_window(0..border.len(), &mut replay));
        assert!(replay.is_empty());
    }

    #[test]
    fn source_blocks_take_the_themes_syntax_colours_on_every_path() {
        let (file, problems) = faces::parse_faces_file("[themes.nord]\nsyntax-theme = \"Nord\"\n");
        assert!(problems.is_empty(), "{problems:?}");
        faces::activate(&[]);
        let default_row = content_row(true);
        let printed = || {
            let print = crate::render::render(BLOCK, 60, true);
            foregrounds(print.lines().nth(1).unwrap())
                .into_iter()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        assert_eq!(printed(), foregrounds(&default_row));

        faces::activate(&[&file.themes["nord"]]);
        let nord_row = content_row(true);
        // The same text in other colours.
        assert_eq!(
            ov_text::strip_ansi(&nord_row),
            ov_text::strip_ansi(&default_row)
        );
        assert_ne!(foregrounds(&nord_row), foregrounds(&default_row));
        assert!(foregrounds(&nord_row).len() > 2, "{nord_row:?}");
        // --print renders the theme's colours...
        assert_eq!(printed(), foregrounds(&nord_row));
        // ...and so does the viewer's cache, whose worker thread does not
        // share this test thread's theme: the cache carries it.
        assert_eq!(cached_row(), nord_row);

        faces::activate(&[]);
        assert_eq!(content_row(true), default_row);
        assert_eq!(cached_row(), default_row);
    }

    const FENCED: &str = "#+begin_src markdown\n```rust\nfn main() {}\n```\n#+end_src\n";

    /// The fence's content row of a render with `highlight_source_blocks`.
    fn fence_row(highlight_source_blocks: bool) -> String {
        let rendered = crate::render::render_view_with_source_highlighting(
            FENCED,
            60,
            true,
            &crate::folds::Folds::new(),
            false,
            highlight_source_blocks,
            crate::render::ParagraphLayout {
                fill_column: 80,
                markdown: false,
                keywords: None,
                headings: Default::default(),
                decorations: Default::default(),
            },
            crate::document::LiteralView::NONE,
            None,
        );
        rendered.text.lines().nth(2).unwrap().to_owned()
    }

    #[test]
    fn fenced_highlighter_belongs_to_the_highlighting_path() {
        // The render on the UI thread draws blocks plain for the worker:
        // it must not build a highlighter for a fence inside one.
        let mut block = CodeBlock::new("src", "markdown", Some("markdown"), 60, false);
        block.content("```rust", true, None);
        assert!(block.fenced_highlighter.is_none());
        let row = block.content("fn main() {}", true, None).remove(0);
        // Only the two frame bars are coloured.
        assert_eq!(foregrounds(&row).len(), 2, "{row:?}");
        let plain = fence_row(false);
        assert_eq!(foregrounds(&plain).len(), 2, "{plain:?}");

        // The worker's rows colour the fence with the other blocks' colours.
        let span = CodeBlockSpan {
            start_row: 0,
            end_row: 5,
            start_byte: 0,
            end_byte: FENCED.len(),
            indent: 0,
        };
        let mut cache = CodeHighlightCache::new(FENCED, span, 60);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while cache.line(FENCED, 2).is_none() || cache.waiting() {
            assert!(std::time::Instant::now() < deadline, "no highlighted rows");
            std::thread::yield_now();
        }
        let coloured = cache.line(FENCED, 2).unwrap();
        let words = |row: &str| {
            ov_text::strip_ansi(row)
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        };
        assert_eq!(words(coloured), words(&plain));
        assert!(foregrounds(coloured).len() > 2, "{coloured:?}");
        // --print highlights in the render itself, through the same code.
        assert_eq!(foregrounds(&fence_row(true)), foregrounds(coloured));
    }
}
