//! A document's metadata rows, presented from the file's own bytes: the
//! `Title:` row of an Org file's `#+title:` line with its card state, then a
//! card's `Groups:` and `Depends on:` rows from the meta drawer. A label is
//! its keyword shown with changed case and punctuation, one replacement run
//! per changed character; values are copied, and the title's markup renders
//! as body text does, so every glyph on the rows is a stop with an exact
//! source byte. Only real card IDs and the title's own links are links. Both
//! renderers write the rows first, through [`write`], so plain output, the
//! viewer and the reference renderer share them.

use super::faces;
use super::provenance::{self, Kind, Run};
use super::{Drawn, ParagraphLayout};
use crate::document::structure::{is_card_id, PropertySpan, TitleSpan};
use crate::document::OutlineDocument;
use unicode_width::UnicodeWidthChar;

/// The `Title:` row: the title line and the card state's value bytes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct TitleRow {
    span: TitleSpan,
    state: Option<(usize, usize)>,
}

/// The rows a render presents above the document's own rows, in row order:
/// the title row, then the meta drawer's `GROUPS` and `DEPENDS_ON`. Byte
/// ranges are in the rendered source.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct MetaRows {
    title: Option<TitleRow>,
    fields: [Option<PropertySpan>; 2],
}

impl MetaRows {
    /// The rows of `document` for a render of its first `source_len` bytes,
    /// or `None` when it shows none. An Org file's title shows unless the
    /// first heading already holds it (ignoring case), so the title is not
    /// read twice.
    pub(crate) fn of(
        document: &OutlineDocument,
        source_len: usize,
        theme: &'static faces::ResolvedTheme,
    ) -> Option<Self> {
        let card = document.card_metadata();
        let inside = |span: &PropertySpan| span.key.0 > 0 && span.value.1 <= source_len;
        let title = document
            .mode()
            .org_source()
            .then(|| document.structure().title_span())
            .flatten()
            .filter(|span| span.value.1 <= source_len && distinct(document, span, theme))
            .map(|span| TitleRow {
                span,
                state: card
                    .and_then(|card| card.state_span)
                    .filter(inside)
                    .map(|state| state.value),
            });
        let rows = Self {
            title,
            fields: [
                card.and_then(|card| card.groups_span).filter(inside),
                card.and_then(|card| card.depends_on_span).filter(inside),
            ],
        };
        (rows.title.is_some() || rows.fields.iter().any(Option::is_some)).then_some(rows)
    }

    /// Whether the rows include the `Title:` row.
    pub(crate) fn shows_title(self) -> bool {
        self.title.is_some()
    }
}

/// Whether the title at `span` says something the first heading does not.
fn distinct(
    document: &OutlineDocument,
    span: &TitleSpan,
    theme: &'static faces::ResolvedTheme,
) -> bool {
    let title = super::plain_title_text_in(&document[span.value.0..span.value.1], theme);
    if title.is_empty() {
        return false;
    }
    document
        .structure()
        .headings
        .iter()
        .find(|heading| !heading.metadata)
        .is_none_or(|first| !first.title.to_lowercase().contains(&title.to_lowercase()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Style {
    Plain,
    Label,
    Link,
    State,
    Title,
}

/// Where a displayed glyph comes from.
#[derive(Clone, Copy, Debug)]
enum Map {
    /// The source byte it copies.
    Copy(usize),
    /// The source syntax it stands for.
    Replace(usize, usize),
    /// Syntax shown as nothing: no glyph, a hidden run at its place.
    Hide(usize, usize),
}

impl Map {
    fn source(self, ch: char) -> (usize, usize) {
        match self {
            Self::Copy(at) => (at, at + ch.len_utf8()),
            Self::Replace(from, to) | Self::Hide(from, to) => (from, to),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Glyph {
    ch: char,
    style: Style,
    map: Map,
    /// The link that starts at this glyph.
    link: Option<Drawn>,
    /// Trailing whitespace of its atom, dropped at a row break.
    trailing: bool,
}

impl Glyph {
    fn width(self) -> usize {
        match self.map {
            Map::Hide(..) => 0,
            _ => self.ch.width().unwrap_or(0),
        }
    }
}

/// What atoms read their glyphs from: the rendered source and the title's
/// rendered glyphs ([`title_glyphs`]).
struct Text<'a> {
    source: &'a str,
    pieces: &'a [Glyph],
}

/// One unbreakable piece of a row: a label with the gap after it, a value
/// word with the separator after it, the card state, or a word of the
/// rendered title.
#[derive(Clone, Copy)]
enum Atom {
    Label {
        key: (usize, usize),
        gap: (usize, usize),
    },
    Word {
        word: (usize, usize),
        id: bool,
        separator: (usize, usize),
        /// Spaces between two card IDs, shown as `, `.
        list: bool,
    },
    /// The card state, then a space standing for it.
    State { value: (usize, usize) },
    /// Title glyphs `word`, then their separator glyphs, by index.
    Pieces {
        word: (usize, usize),
        separator: (usize, usize),
    },
}

/// Copied text: tabs and control characters show as a space standing for
/// their byte. Glyphs from byte `trailing` on are trailing whitespace.
fn copied(
    source: &str,
    (start, end): (usize, usize),
    style: Style,
    trailing: usize,
    visit: &mut impl FnMut(Glyph),
) {
    for (offset, ch) in source[start..end].char_indices() {
        let at = start + offset;
        visit(Glyph {
            ch: shown(ch),
            style,
            map: copy_map(ch, at),
            link: None,
            trailing: at >= trailing,
        });
    }
}

fn shown(ch: char) -> char {
    if ch == '\t' || ch.is_control() {
        ' '
    } else {
        ch
    }
}

fn copy_map(ch: char, at: usize) -> Map {
    if ch == '\t' || ch.is_control() {
        Map::Replace(at, at + ch.len_utf8())
    } else {
        Map::Copy(at)
    }
}

impl Atom {
    fn glyphs(self, text: &Text<'_>, mut visit: impl FnMut(Glyph)) {
        let source = text.source;
        let glyph = |ch, style, map, trailing| Glyph {
            ch,
            style,
            map,
            link: None,
            trailing,
        };
        match self {
            Self::Label { key, gap } => {
                for (offset, ch) in source[key.0..key.1].char_indices() {
                    let at = key.0 + offset;
                    let shown = match ch {
                        '_' => ' ',
                        _ if offset == 0 => ch.to_ascii_uppercase(),
                        _ => ch.to_ascii_lowercase(),
                    };
                    let map = if shown == ch {
                        Map::Copy(at)
                    } else {
                        Map::Replace(at, at + ch.len_utf8())
                    };
                    visit(glyph(shown, Style::Label, map, false));
                }
                visit(glyph(':', Style::Label, Map::Copy(key.1), false));
                let map = match &source[gap.0..gap.1] {
                    " " => Map::Copy(gap.0),
                    // A value right after the colon: the space stands for it.
                    "" => Map::Replace(key.1, key.1 + 1),
                    _ => Map::Replace(gap.0, gap.1),
                };
                visit(glyph(' ', Style::Plain, map, true));
            }
            Self::Word {
                word,
                id,
                separator,
                list,
            } => {
                let style = if id { Style::Link } else { Style::Plain };
                let mut first = id;
                copied(source, word, style, usize::MAX, &mut |mut glyph| {
                    if first {
                        glyph.link = Some(Drawn::card(word.0, word.1));
                        first = false;
                    }
                    visit(glyph);
                });
                if list {
                    let map = Map::Replace(separator.0, separator.1);
                    visit(glyph(',', Style::Plain, map, false));
                    visit(glyph(' ', Style::Plain, map, true));
                } else {
                    let text = &source[separator.0..separator.1];
                    let trailing = separator.0 + text.trim_end().len();
                    copied(source, separator, Style::Plain, trailing, &mut visit);
                }
            }
            Self::State { value } => {
                copied(source, value, Style::State, usize::MAX, &mut visit);
                let map = Map::Replace(value.0, value.1);
                visit(glyph(' ', Style::Plain, map, true));
            }
            Self::Pieces { word, separator } => {
                for piece in &text.pieces[word.0..word.1] {
                    visit(*piece);
                }
                for piece in &text.pieces[separator.0..separator.1] {
                    visit(Glyph {
                        trailing: true,
                        ..*piece
                    });
                }
            }
        }
    }

    /// Columns of its glyphs before the trailing whitespace.
    fn width(self, text: &Text<'_>) -> usize {
        let mut width = 0;
        self.glyphs(text, |glyph| {
            if !glyph.trailing {
                width += glyph.width();
            }
        });
        width
    }

    /// Columns of its trailing whitespace.
    fn trailing_width(self, text: &Text<'_>) -> usize {
        let mut width = 0;
        self.glyphs(text, |glyph| {
            if glyph.trailing {
                width += glyph.width();
            }
        });
        width
    }
}

fn separator(ch: char) -> bool {
    ch == ',' || ch.is_whitespace()
}

/// The value words of a property, each with the separator after it.
struct Words<'a> {
    source: &'a str,
    at: usize,
    end: usize,
}

impl Iterator for Words<'_> {
    type Item = Atom;
    fn next(&mut self) -> Option<Atom> {
        if self.at >= self.end {
            return None;
        }
        let text = &self.source[..self.end];
        let word_end = text[self.at..]
            .find(separator)
            .map_or(self.end, |n| self.at + n);
        let next = text[word_end..]
            .find(|ch: char| !separator(ch))
            .map_or(self.end, |n| word_end + n);
        let next_end = text[next..].find(separator).map_or(self.end, |n| next + n);
        let id = is_card_id(&text[self.at..word_end]);
        let atom = Atom::Word {
            word: (self.at, word_end),
            id,
            separator: (word_end, next),
            list: id
                && next < next_end
                && is_card_id(&text[next..next_end])
                && !text[word_end..next].contains(','),
        };
        self.at = next;
        Some(atom)
    }
}

/// The title's words: glyphs up to a shown space, then the spaces.
struct PieceWords<'a> {
    pieces: &'a [Glyph],
    at: usize,
}

impl Iterator for PieceWords<'_> {
    type Item = Atom;
    fn next(&mut self) -> Option<Atom> {
        if self.at >= self.pieces.len() {
            return None;
        }
        let space = |glyph: &Glyph| glyph.ch == ' ' && !matches!(glyph.map, Map::Hide(..));
        let rest = &self.pieces[self.at..];
        let word_end = self.at + rest.iter().position(space).unwrap_or(rest.len());
        let rest = &self.pieces[word_end..];
        let next = word_end
            + rest
                .iter()
                .position(|glyph| !space(glyph))
                .unwrap_or(rest.len());
        let atom = Atom::Pieces {
            word: (self.at, word_end),
            separator: (word_end, next),
        };
        self.at = next;
        Some(atom)
    }
}

/// The title value at `start..end` of `source` as glyphs, its markup
/// rendered as body text renders it: the one nested render the title's
/// display form uses ([`super::plain_title_text_in`]), its runs and links
/// moved onto the value's own bytes. Hidden markup becomes [`Map::Hide`]
/// glyphs, and a drawn link marks its first glyph.
fn title_glyphs(
    source: &str,
    (start, end): (usize, usize),
    theme: &'static faces::ResolvedTheme,
    color: bool,
    layout: ParagraphLayout,
) -> Vec<Glyph> {
    let title = &source[start..end];
    let mut glyphs = Vec::with_capacity(title.len());
    if !title.contains(super::TITLE_MARKUP) && !title.contains("://") {
        copied(
            source,
            (start, end),
            Style::Title,
            usize::MAX,
            &mut |glyph| glyphs.push(glyph),
        );
        return glyphs;
    }
    // A leading word keeps a title such as `* x` from reading as a heading.
    const LEAD: usize = 2;
    let input = format!("x {title}");
    let width = input.len() + 80;
    let mut out = super::RenderOutput::default();
    super::PositionRenderer::default().render(
        &super::RenderInput {
            theme,
            source: &input,
            width,
            color,
            folded: &crate::folds::Folds::new(),
            show_drawers: false,
            highlight_source_blocks: false,
            layout: ParagraphLayout {
                fill_column: width,
                markdown: false,
                keywords: None,
                headings: super::HeadingDisplay::default(),
                decorations: layout.decorations,
            },
            literals: crate::document::LiteralView::NONE,
            todo: None,
            card: None,
        },
        &mut out,
    );
    let at = |byte: usize| start + byte - LEAD;
    let link_face = theme.face(faces::LINK).ansi;
    let mut drawn = out.drawn.iter().filter(|drawn| !drawn.anchor);
    let mut link = false;
    let mut starts: Option<Drawn> = None;
    let push =
        |glyphs: &mut Vec<Glyph>, ch: char, map: Map, link: bool, starts: &mut Option<Drawn>| {
            glyphs.push(Glyph {
                ch,
                style: if link { Style::Link } else { Style::Title },
                map,
                link: if link { starts.take() } else { None },
                trailing: false,
            });
        };
    // Mapped renders record no runs for their escapes: they are the text
    // between runs.
    let mut escapes_from = 0;
    for run in &out.provenance {
        let gap = out.text.get(escapes_from..run.rendered.start).unwrap_or("");
        escapes_from = escapes_from.max(run.rendered.end);
        let bytes = gap.as_bytes();
        let mut from = bytes
            .iter()
            .position(|byte| *byte == 0x1b)
            .unwrap_or(bytes.len());
        while from < bytes.len() {
            let to = pere_text::escape_end(bytes, from);
            let sequence = &gap[from..to];
            if sequence == link_face {
                link = true;
                starts = drawn
                    .next()
                    .copied()
                    .filter(|drawn| drawn.target.0 >= LEAD)
                    .map(|drawn| Drawn {
                        target: (at(drawn.target.0), at(drawn.target.1)),
                        ..drawn
                    });
            } else if sequence == "\x1b[0m" {
                link = false;
                starts = None;
            }
            from = to
                + bytes[to..]
                    .iter()
                    .position(|byte| *byte == 0x1b)
                    .unwrap_or(bytes.len() - to);
        }
        let rendered = &out.text[run.rendered.clone()];
        match run.kind {
            Kind::Appearance => {}
            Kind::Decoration => {}
            Kind::Hidden if run.source.start >= LEAD => push(
                &mut glyphs,
                ' ',
                Map::Hide(at(run.source.start), at(run.source.end)),
                false,
                &mut starts,
            ),
            Kind::Hidden => {}
            Kind::Copied => {
                for (offset, ch) in rendered.char_indices() {
                    let byte = run.source.start + offset;
                    if byte < LEAD || ch == '\n' {
                        continue;
                    }
                    push(
                        &mut glyphs,
                        shown(ch),
                        copy_map(ch, at(byte)),
                        link,
                        &mut starts,
                    );
                }
            }
            Kind::Replacement if run.source.start >= LEAD => {
                let map = Map::Replace(at(run.source.start), at(run.source.end));
                for ch in rendered.chars().filter(|ch| *ch != '\n') {
                    push(&mut glyphs, shown(ch), map, link, &mut starts);
                }
            }
            Kind::Replacement => {}
        }
    }
    if !glyphs.iter().any(|glyph| glyph.width() > 0) {
        glyphs.clear();
        copied(
            source,
            (start, end),
            Style::Title,
            usize::MAX,
            &mut |glyph| glyphs.push(glyph),
        );
    }
    glyphs
}

/// The output a row writer appends to, with the face escapes it writes.
struct Rows<'a, const MAPPED: bool> {
    text: &'a mut String,
    runs: &'a mut Vec<Run>,
    drawn: &'a mut Vec<Drawn>,
    color: bool,
    label: &'static str,
    link: &'static str,
    continuation: &'static str,
    title: &'static str,
    state: &'static str,
    style: Style,
    column: usize,
    rows: usize,
}

impl<const MAPPED: bool> Rows<'_, MAPPED> {
    fn escape(&mut self, sequence: &str) {
        provenance::appearance_if::<MAPPED>(self.text, self.runs, sequence);
    }
    fn set_style(&mut self, style: Style, link: Option<Drawn>) {
        if !self.color || (style == self.style && link.is_none()) {
            return;
        }
        if self.style != Style::Plain {
            self.escape("\x1b[0m");
        }
        match (style, link) {
            (Style::Plain, _) => {}
            (Style::Label, _) => self.escape(self.label),
            (Style::State, _) => self.escape(self.state),
            (Style::Title, _) => self.escape(self.title),
            (Style::Link, Some(link)) => {
                self.drawn.push(link);
                self.escape(self.link);
            }
            // A link cut by a row break goes on in the continuation face.
            (Style::Link, None) => self.escape(self.continuation),
        }
        self.style = style;
    }
    fn glyph(&mut self, glyph: Glyph) {
        if let Map::Hide(from, to) = glyph.map {
            provenance::hidden_if::<MAPPED>(self.runs, self.text.len(), from..to);
            return;
        }
        self.set_style(glyph.style, glyph.link);
        let start = self.text.len();
        self.text.push(glyph.ch);
        self.column += glyph.width();
        if !MAPPED {
            return;
        }
        let rendered = start..self.text.len();
        match glyph.map {
            Map::Copy(at) => provenance::push(
                self.runs,
                Run {
                    kind: Kind::Copied,
                    rendered,
                    source: at..at + glyph.ch.len_utf8(),
                },
            ),
            Map::Replace(from, to) => {
                // The glyphs of one multi-glyph replacement share one run.
                if let Some(last) = self.runs.last_mut().filter(|last| {
                    last.kind == Kind::Replacement
                        && last.source == (from..to)
                        && last.rendered.end == start
                }) {
                    last.rendered.end = rendered.end;
                } else {
                    self.runs.push(Run {
                        kind: Kind::Replacement,
                        rendered,
                        source: from..to,
                    });
                }
            }
            Map::Hide(..) => {}
        }
    }
    /// Trailing whitespace a row break drops: hidden syntax at the break.
    fn drop_glyph(&mut self, glyph: Glyph) {
        let (from, to) = glyph.map.source(glyph.ch);
        provenance::hidden_if::<MAPPED>(self.runs, self.text.len(), from..to);
    }
    /// Ends the row; a face cut by the break opens again with the next glyph.
    fn end_row(&mut self) {
        if self.color && self.style != Style::Plain {
            self.escape("\x1b[0m");
        }
        self.style = Style::Plain;
        self.text.push('\n');
        self.rows += 1;
        self.column = 0;
    }
    fn indent(&mut self, columns: usize) {
        provenance::decoration_spaces_if::<MAPPED>(self.text, self.runs, columns);
        self.column = columns;
    }
    fn full(&self, rows: usize, row_limit: Option<usize>) -> bool {
        row_limit.is_some_and(|limit| rows >= limit)
    }

    /// Writes one row: the syntax `hidden` before its label, the label, then
    /// `words`, wrapped to `width` with continuation rows hung under the
    /// value when the label leaves room. Sets `stopped` once a break would
    /// pass the row limit: nothing more is written, so no row runs past the
    /// width instead.
    #[allow(clippy::too_many_arguments)] // The row's parts and the shared wrap state.
    fn row(
        &mut self,
        text: &Text<'_>,
        hidden: (usize, usize),
        label: Atom,
        words: impl Iterator<Item = Atom>,
        width: usize,
        row_limit: Option<usize>,
        stopped: &mut bool,
    ) {
        provenance::hidden_if::<MAPPED>(self.runs, self.text.len(), hidden.0..hidden.1);
        label.glyphs(text, |glyph| {
            if glyph.trailing || *stopped {
                return;
            }
            // A label wider than the whole row breaks between glyphs.
            if self.column > 0 && self.column + glyph.width() > width {
                if self.full(self.rows + 1, row_limit) {
                    *stopped = true;
                    return;
                }
                self.end_row();
            }
            self.glyph(glyph);
        });
        let hang = label.width(text) + label.trailing_width(text);
        let hang = if hang * 2 <= width { hang } else { 0 };
        let mut pending = label;
        for atom in words {
            if *stopped {
                break;
            }
            let needed = pending.trailing_width(text) + atom.width(text);
            if self.column > hang && self.column + needed > width {
                if self.full(self.rows + 1, row_limit) {
                    *stopped = true;
                    break;
                }
                pending.glyphs(text, |glyph| {
                    if glyph.trailing {
                        self.drop_glyph(glyph);
                    }
                });
                self.end_row();
                self.indent(hang);
            } else {
                pending.glyphs(text, |glyph| {
                    if glyph.trailing {
                        self.glyph(glyph);
                    }
                });
            }
            atom.glyphs(text, |glyph| {
                if glyph.trailing || *stopped {
                    return;
                }
                // A word wider than a whole row breaks between glyphs.
                if self.column > hang && self.column + glyph.width() > width {
                    if self.full(self.rows + 1, row_limit) {
                        *stopped = true;
                        return;
                    }
                    self.end_row();
                    self.indent(hang);
                }
                self.glyph(glyph);
            });
            pending = atom;
        }
        // Values are trimmed, so only an empty value leaves a label's gap.
        if !*stopped {
            pending.glyphs(text, |glyph| {
                if glyph.trailing {
                    self.glyph(glyph);
                }
            });
        }
        self.end_row();
    }
}

/// Writes the metadata rows of `rows` at the start of a render of `source`,
/// wrapped to `width` columns, and returns how many rows it wrote, at most
/// `row_limit`. Coloured rows draw labels in the document keyword face, the
/// state in its keyword's face, the title in the document title face and
/// each card ID or title link as a link, pushing its [`Drawn`] entry. Card
/// rows allocate nothing beyond the output's own growth; a title with markup
/// renders it once.
#[allow(clippy::too_many_arguments)] // The rows' input and the three output arenas.
pub(super) fn write<const MAPPED: bool>(
    rows: Option<MetaRows>,
    source: &str,
    theme: &'static faces::ResolvedTheme,
    color: bool,
    layout: ParagraphLayout,
    width: usize,
    row_limit: Option<usize>,
    text: &mut String,
    runs: &mut Vec<Run>,
    drawn: &mut Vec<Drawn>,
) -> usize {
    let Some(rows) = rows else {
        return 0;
    };
    let mut out = Rows::<MAPPED> {
        text,
        runs,
        drawn,
        color,
        label: theme.face(faces::ORG_DOCUMENT_INFO_KEYWORD).ansi,
        link: theme.face(faces::LINK).ansi,
        continuation: theme.link_continuation(),
        title: theme.face(faces::ORG_DOCUMENT_TITLE).ansi,
        state: "",
        style: Style::Plain,
        column: 0,
        rows: 0,
    };
    let mut stopped = false;
    if let Some(title) = rows.title.filter(|_| !out.full(0, row_limit)) {
        let pieces = title_glyphs(source, title.span.value, theme, color, layout);
        let text = Text {
            source,
            pieces: &pieces,
        };
        if let Some(state) = title.state {
            out.state = layout.keyword_face_in(&source[state.0..state.1], theme);
        }
        let label = Atom::Label {
            key: title.span.key,
            gap: (title.span.key.1 + 1, title.span.value.0),
        };
        let state = title.state.map(|value| Atom::State { value });
        let words = state.into_iter().chain(PieceWords {
            pieces: &pieces,
            at: 0,
        });
        // `#+` is hidden syntax at the label's start.
        let hidden = (title.span.key.0 - 2, title.span.key.0);
        out.row(&text, hidden, label, words, width, row_limit, &mut stopped);
    }
    let text = Text {
        source,
        pieces: &[],
    };
    for span in rows.fields.into_iter().flatten() {
        if stopped || out.full(out.rows, row_limit) {
            break;
        }
        let label = Atom::Label {
            key: span.key,
            gap: (span.key.1 + 1, span.value.0),
        };
        let words = Words {
            source,
            at: span.value.0,
            end: span.value.1,
        };
        // The key's leading colon is hidden syntax at the label's start.
        let hidden = (span.key.0 - 1, span.key.0);
        out.row(&text, hidden, label, words, width, row_limit, &mut stopped);
    }
    out.rows
}

#[cfg(test)]
mod tests;
