//! Org and Markdown tables: column layout per table group, cell wrapping
//! and row painting.

use super::{
    Decorations, Drawn, Markup, OrgStructure, StableHashMap, block_at, excluded_overlaps,
    inline_text, take_cell_drawn, untab,
};
use crate::faces;
use crate::glyph_width::{GlyphAdvance, GlyphColumns, continues_glyph, visible_width};
use crate::provenance;

use unicode_width::UnicodeWidthChar;

/// Whether a table row is an Org rule such as `|---+---|` or `|---|---|`.
/// The Markdown projection rewrites GitHub delimiter rows into this form.
fn table_rule(line: &str) -> bool {
    line.trim().starts_with("|-")
}

/// Shared structural row recognition; callers supply literal/block eligibility.
pub(crate) fn table_line(line: &str) -> bool {
    table_rule(line) || (line.trim_start().starts_with('|') && line.trim_end().ends_with('|'))
}

/// Inline objects whose starts lie in this row. Bound the slice before
/// looking for literals, so a row never scans another row's markup.
fn row_spans<'a>(markup: Markup<'a>, offset: usize, len: usize) -> &'a [super::InlineSpan] {
    let first = markup.spans.partition_point(|span| span.0 < offset);
    let last = first + markup.spans[first..].partition_point(|span| span.0 < offset + len);
    &markup.spans[first..last]
}

/// Split only structural pipes. A projection's literal spans answer whether
/// a pipe is text; the table behaviour is shared by every document mode.
fn table_cells<'a>(
    line: &'a str,
    offset: usize,
    markup: Markup<'a>,
) -> Option<impl Iterator<Item = &'a str> + 'a> {
    let trimmed = line.trim();
    let inner = trimmed.strip_prefix('|')?.strip_suffix('|')?;
    if table_rule(trimmed) {
        return None;
    }
    let base = offset + line.len() - line.trim_start().len() + 1;
    let mut literals = row_spans(markup, offset, line.len())
        .iter()
        .filter(|span| {
            matches!(
                span.2,
                super::LITERAL_CODE
                    | super::LITERAL_ESCAPED
                    | super::LITERAL_COMMENT
                    | super::LITERAL_TEXT
                    | super::LITERAL_PROTECTED
            )
        })
        .peekable();
    let mut pipes = inner.match_indices('|');
    let mut start = 0;
    let mut finished = false;
    Some(std::iter::from_fn(move || {
        if finished {
            return None;
        }
        for (at, _) in pipes.by_ref() {
            let position = base + at;
            while literals.peek().is_some_and(|span| span.1 <= position) {
                literals.next();
            }
            if literals.peek().is_some_and(|span| span.0 <= position) {
                continue;
            }
            let cell = &inner[start..at];
            start = at + 1;
            return Some(cell);
        }
        finished = true;
        Some(&inner[start..])
    }))
}

/// Shrinks `widths` (each column's longest cell) toward `mins` (each column's
/// longest word) until the columns fit `available`. Once every column holds
/// its longest word, the spare width is shared in proportion to how far each
/// column is above that minimum, so a column of short cells never gets more
/// than its longest cell while another column wraps. When even the minimums
/// do not fit, every column is capped to one shared width.
pub(super) fn fit_table_widths(widths: &mut [usize], mins: &[usize], available: usize) {
    if widths.is_empty() {
        return;
    }
    let budget = available.saturating_sub(3 * widths.len() + 1);
    if widths.iter().sum::<usize>() > budget {
        let floor_sum = widths
            .iter()
            .zip(mins)
            .map(|(width, min)| (*min).min(*width))
            .sum::<usize>();
        if floor_sum >= budget {
            for (width, min) in widths.iter_mut().zip(mins) {
                *width = (*min).min(*width);
            }
            cap_table_widths(widths, budget);
        } else {
            let extra = budget - floor_sum;
            let need = widths
                .iter()
                .zip(mins)
                .map(|(width, min)| width - (*min).min(*width))
                .sum::<usize>();
            let given = widths
                .iter()
                .zip(mins)
                .map(|(width, min)| extra * (width - (*min).min(*width)) / need)
                .sum::<usize>();
            // Integer division leaves a few cells: hand them out left to
            // right to columns still below their longest cell.
            let mut left = extra - given;
            for (width, min) in widths.iter_mut().zip(mins) {
                let min = (*min).min(*width);
                let mut share = extra * (*width - min) / need;
                if left > 0 && min + share < *width {
                    share += 1;
                    left -= 1;
                }
                *width = min + share;
            }
        }
    }
    for width in widths {
        *width = (*width).max(1);
    }
}

/// The structural floor includes every border, padding and positive column.
pub(super) fn table_needs_clipping(columns: usize, available: usize) -> bool {
    columns.saturating_mul(4).saturating_add(1) > available
}

/// The affiliated keyword `OrgBlock::KeyTable` writes to mark the next
/// table's first column as keys, which yield their width to the text beside
/// them on narrow frames ([`yield_key_column`]). Any `#+attr_pere:` line
/// above a table may carry the property ([`table_has_key_column`]).
pub(crate) const KEY_COLUMN_ATTRIBUTE: &str = "#+attr_pere: :key-column t";

/// Whether an Org keyword can be affiliated with the following element.
/// The names follow Org's `org-element-affiliated-keywords`, plus ATTR_ backends.
fn affiliated_keyword(line: &str) -> bool {
    let Some(rest) = line.trim_start().strip_prefix("#+") else {
        return false;
    };
    let Some((key, _)) = rest.split_once(':') else {
        return false;
    };
    let key = if let Some((key, optional)) = key.split_once('[') {
        if !optional.ends_with(']') {
            return false;
        }
        key
    } else {
        key
    };
    key.get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("ATTR_"))
        || [
            "CAPTION", "DATA", "HEADER", "HEADERS", "LABEL", "NAME", "PLOT", "RESNAME", "RESULT",
            "RESULTS", "SOURCE", "SRCNAME", "TBLNAME",
        ]
        .iter()
        .any(|name| key.eq_ignore_ascii_case(name))
}

/// Whether affiliated `#+attr_pere:` keywords set `:key-column` to a
/// value other than `nil`. The first property occurrence in source order wins.
pub(super) fn table_has_key_column(source: &str, table_start: usize) -> bool {
    const KEYWORD: &str = "#+attr_pere:";
    let mut setting = None;
    for line in source
        .get(..table_start)
        .unwrap_or_default()
        .lines()
        .rev()
        .take_while(|line| affiliated_keyword(line))
    {
        let line = line.trim_start();
        let Some(keyword) = line.get(..KEYWORD.len()) else {
            continue;
        };
        if !keyword.eq_ignore_ascii_case(KEYWORD) {
            continue;
        }
        let mut words = line[KEYWORD.len()..].split_whitespace();
        while let Some(word) = words.next() {
            if word == ":key-column" {
                let value = words.next();
                setting =
                    Some(value.is_some_and(|value| !value.starts_with(':') && value != "nil"));
                break;
            }
        }
    }
    setting.unwrap_or(false)
}

/// Narrow a fitted key column so the last column (the text the keys
/// describe) keeps a readable width, through the key-column rule `M-x`
/// uses. Unlike `M-x`, the column never disappears: it keeps a minimum
/// width and its long keys wrap, so every key stays listed. `natural_last`
/// is the last column's longest cell.
fn yield_key_column(widths: &mut [usize], natural_last: usize, available: usize) {
    /// Cells the described text keeps before the key column shrinks.
    const TEXT_CELLS: usize = 28;
    /// The narrowest key column: `<document-link>,` and `<down-mouse-1>,`
    /// fit whole.
    const KEY_CELLS: usize = 16;
    let [key, middle @ .., last] = widths else {
        return;
    };
    let budget = available.saturating_sub(3 * (middle.len() + 2) + 1);
    let middle_cells = middle.iter().sum::<usize>();
    let rule = crate::key_column::KeyColumnRule {
        reserved: middle_cells + natural_last.min(TEXT_CELLS),
        min_cells: KEY_CELLS,
        floor: crate::key_column::KeyColumnFloor::Keep,
    };
    let narrowed = crate::key_column::key_column_cells(budget, *key, rule).max(1);
    if narrowed < *key {
        *key = narrowed;
        let room = budget.saturating_sub(middle_cells + narrowed);
        *last = (*last).max(room.min(natural_last)).max(1);
    }
}

/// Choose one fallback for both table emitters, preserving ordinary fitting.
/// A `key_column` table's first column yields to its last ([`yield_key_column`]).
pub(super) fn layout_table_widths(
    widths: &mut [usize],
    mins: &[usize],
    available: usize,
    clip_available: usize,
    centered: bool,
    key_column: bool,
) -> bool {
    let clipped = table_needs_clipping(widths.len(), clip_available);
    if clipped {
        for width in widths.iter_mut() {
            *width = (*width).max(1);
        }
    } else {
        let natural_last = widths.last().copied().unwrap_or(0);
        fit_table_widths(widths, mins, available);
        if key_column {
            yield_key_column(widths, natural_last, available);
        }
        if centered {
            expand_centered_table(widths, available);
        }
    }
    clipped
}

/// Clip a completed table row using the same cell geometry as the canvas.
/// Return whether the row was cut so callers can discard its layout recipe.
#[allow(clippy::too_many_arguments)] // The snapshot joins the existing shared conversion inputs.
pub(super) fn clip_table_row<const MAPPED: bool>(
    theme: &'static faces::ResolvedTheme,
    text: &mut String,
    runs: &mut Vec<provenance::Run>,
    row: (usize, usize),
    width: usize,
    drawn: &mut Vec<Drawn>,
    first_drawn: usize,
    color: bool,
) -> bool {
    let (first_run, row_start) = row;
    let row = &text[row_start..];
    let bytes = row.as_bytes();
    let mut geometry = GlyphColumns::new(0);
    let mut at = 0;
    let mut end = 0;
    let mut lead = 0;
    let mut cut = None;
    while at < row.len() {
        if bytes[at] == 0x1b {
            at = pere_text::escape_end(bytes, at);
            continue;
        }
        let ch = row[at..].chars().next().unwrap();
        let next = at + ch.len_utf8();
        match geometry.push(ch) {
            GlyphAdvance::Cell { .. } => {
                if geometry.column() > width {
                    cut = Some(end);
                    break;
                }
                lead = end;
            }
            GlyphAdvance::Append { widened: true, .. } if geometry.column() > width => {
                cut = Some(lead);
                break;
            }
            _ => {}
        }
        end = next;
        at = next;
    }
    let Some(cut) = cut else { return false };
    let absolute = row_start + cut;
    // A drawn target corresponds to a visible face; discard any faces whose
    // opening escape was clipped with the cell that carried it.
    let mut visible_faces = 0;
    let mut at = row_start;
    while at < absolute {
        if text.as_bytes()[at] == 0x1b {
            let end = pere_text::escape_end(text.as_bytes(), at);
            let escape = &text[at..end];
            if escape == theme.face(faces::LINK).ansi
                || escape == theme.face(super::ORG_ANCHOR_STYLE).ansi
            {
                visible_faces += 1;
            }
            at = end;
        } else {
            at += text[at..].chars().next().unwrap().len_utf8();
        }
    }
    drawn.truncate(first_drawn + visible_faces.min(drawn.len() - first_drawn));
    if MAPPED {
        let mut keep = first_run;
        for index in first_run..runs.len() {
            let run = &runs[index];
            if run.rendered.start > absolute
                || (run.rendered.start == absolute && !run.rendered.is_empty())
            {
                continue;
            }
            let mut retained = run.clone();
            retained.rendered.end = retained.rendered.end.min(absolute);
            if retained.kind == provenance::Kind::Copied {
                retained.source.end = retained.source.start + retained.rendered.len();
            }
            runs[keep] = retained;
            keep += 1;
        }
        runs.truncate(keep);
    }
    text.truncate(absolute);
    if color {
        provenance::appearance_if::<MAPPED>(text, runs, "\x1b[0m");
    }
    true
}

/// Caps every width to the largest shared value that fits `budget`.
fn cap_table_widths(widths: &mut [usize], budget: usize) {
    let mut low = 1;
    let mut high = widths.iter().copied().max().unwrap_or(1).max(1);
    while low < high {
        let cap = low + (high - low).div_ceil(2);
        if widths.iter().map(|width| (*width).min(cap)).sum::<usize>() <= budget {
            low = cap;
        } else {
            high = cap - 1;
        }
    }
    for width in widths {
        *width = (*width).min(low).max(1);
    }
}

/// The width of the widest word of `text`: the least a column can shrink to
/// without breaking a word.
pub(super) fn longest_word_width(text: &str) -> usize {
    let bytes = text.as_bytes();
    if bytes.is_ascii() && !bytes.contains(&0x1b) {
        // Plain ASCII: a word's width is its byte count.
        let mut longest = 0;
        let mut run = 0;
        for byte in bytes {
            if byte.is_ascii_whitespace() {
                longest = longest.max(run);
                run = 0;
            } else {
                run += 1;
            }
        }
        return longest.max(run);
    }
    text.split_whitespace()
        .map(visible_width)
        .max()
        .unwrap_or(0)
}

#[repr(C)]
pub(super) struct TableGroup {
    pub(super) end_row: usize,
    pub(super) width_start: usize,
    pub(super) width_len: usize,
    pub(super) clipped: bool,
}

#[derive(Default)]
pub(super) struct TableArena {
    pub(super) rows: Vec<usize>,
    pub(super) groups: Vec<TableGroup>,
    pub(super) widths: Vec<usize>,
}

#[allow(clippy::too_many_arguments)] // The snapshot joins the existing shared conversion inputs.
pub(super) fn table_layouts(
    theme: &'static faces::ResolvedTheme,
    source: &str,
    structure: &OrgStructure,
    labels: &StableHashMap<String, String>,
    render_width: usize,
    clip_width: usize,
    center_width: usize,
    plain: bool,
) -> TableArena {
    let mut layouts = TableArena::default();
    let mut group = Vec::new();
    let mut widths_scratch = Vec::<usize>::new();
    let mut mins_scratch = Vec::<usize>::new();
    let mut offset = 0;
    let excluded = &structure.excluded;
    let markup = structure.markup(theme).plain(plain);
    let headings = &structure.headings;
    let mut excluded_cursor = 0;
    let mut block_cursor = 0;
    let mut center_cursor = 0;
    let mut in_center = false;
    let mut flush_group = |group: &mut Vec<(usize, &str)>, centered: bool| {
        if group.is_empty() {
            return;
        }
        // Plain rows are never centred.
        let centered = centered && !plain;
        let widths = &mut widths_scratch;
        let mins = &mut mins_scratch;
        widths.clear();
        mins.clear();
        for (start, line) in group.iter() {
            if let Some(cells) = table_cells(line, *start, markup) {
                let mut cell_offset = *start + line.find('|').unwrap_or(0) + 1;
                for (index, cell) in cells.enumerate() {
                    if widths.len() <= index {
                        widths.push(0);
                        mins.push(0);
                    }
                    // Uncoloured, so it draws no links.
                    let text = inline_text(
                        &untab(cell.trim()),
                        cell_offset + cell.len() - cell.trim_start().len(),
                        markup,
                        false,
                        labels,
                        "",
                        &mut Vec::new(),
                    );
                    widths[index] = widths[index].max(visible_width(&text));
                    mins[index] = mins[index].max(longest_word_width(&text));
                    cell_offset += cell.len() + 1;
                }
            }
        }
        let first = group[0].0;
        let indent = if centered {
            2
        } else {
            headings
                .before(first)
                .map_or(2, |heading| heading.level + 2)
        };
        let available = if centered { center_width } else { render_width };
        let clipped = layout_table_widths(
            widths,
            mins,
            available.saturating_sub(indent),
            clip_width.saturating_sub(if plain { 0 } else { indent }),
            centered,
            table_has_key_column(source, first),
        );
        let width_start = layouts.widths.len();
        let width_len = widths.len();
        layouts.widths.extend_from_slice(widths);
        layouts.rows.extend(group.drain(..).map(|(start, _)| start));
        layouts.groups.push(TableGroup {
            end_row: layouts.rows.len(),
            width_start,
            width_len,
            clipped,
        });
    };
    for raw in source.split_inclusive('\n') {
        let line = raw.trim_end_matches(['\r', '\n']);
        let end = offset + raw.len();
        let hidden = excluded_overlaps(excluded, &mut excluded_cursor, offset, end);
        let in_source = block_at(&structure.blocks, &mut block_cursor, offset).is_some();
        if hidden || in_source || !line.trim_start().starts_with('|') {
            flush_group(&mut group, in_center);
        }
        in_center = block_at(&structure.centers, &mut center_cursor, offset).is_some();
        if !hidden && !in_source && table_line(line) {
            group.push((offset, line));
        }
        offset = end;
    }
    flush_group(&mut group, in_center);
    layouts
}

fn table_chrome<const MAPPED: bool>(
    out: &mut String,
    mapped: &mut Vec<provenance::Run>,
    text: &str,
    appearance: bool,
    base: usize,
) {
    let first = mapped.len();
    if appearance {
        provenance::appearance_if::<MAPPED>(out, mapped, text);
    } else {
        provenance::decoration_if::<MAPPED>(out, mapped, text);
    }
    for run in &mut mapped[first..] {
        run.rendered.start += base;
        run.rendered.end += base;
    }
}

fn table_border<const MAPPED: bool>(
    theme: &'static faces::ResolvedTheme,
    out: &mut String,
    mapped: &mut Vec<provenance::Run>,
    glyph: &str,
    internal: bool,
    color: bool,
    base: usize,
) {
    if color {
        table_chrome::<MAPPED>(
            out,
            mapped,
            theme.face(faces::ORG_TABLE_BORDER).ansi,
            true,
            base,
        );
    }
    if internal {
        let first = mapped.len();
        provenance::cell_separator_if::<MAPPED>(out, mapped, glyph);
        for run in &mut mapped[first..] {
            run.rendered.start += base;
            run.rendered.end += base;
        }
    } else {
        table_chrome::<MAPPED>(out, mapped, glyph, false, base);
    }
    if color {
        table_chrome::<MAPPED>(out, mapped, "\x1b[0m", true, base);
    }
}

trait TableRecipeSink {
    type Checkpoint;
    fn cell_start(&self) -> usize;
    fn cell_window(&self, start: usize) -> std::ops::Range<usize>;
    fn copy(&mut self, copy: provenance::Run, proof: &[provenance::Run]);
    fn admit(&mut self, conversion: &super::conversion::Conversion, start: usize);
    fn checkpoint(&self) -> Self::Checkpoint;
    fn rollback(&mut self, checkpoint: Self::Checkpoint);
    fn register(
        &mut self,
        window: std::ops::Range<usize>,
        checkpoint: Self::Checkpoint,
        source_bearing: bool,
    );
    fn capture(
        &mut self,
        cell: &std::ops::Range<usize>,
        window: std::ops::Range<usize>,
        destination: usize,
    ) -> bool;
}
struct NoTableRecipes;
impl TableRecipeSink for NoTableRecipes {
    type Checkpoint = ();
    fn cell_start(&self) -> usize {
        0
    }
    fn cell_window(&self, _start: usize) -> std::ops::Range<usize> {
        0..0
    }
    fn copy(&mut self, _copy: provenance::Run, _proof: &[provenance::Run]) {}
    fn admit(&mut self, _conversion: &super::conversion::Conversion, _start: usize) {}
    fn checkpoint(&self) {}
    fn rollback(&mut self, _checkpoint: ()) {}
    fn register(
        &mut self,
        _window: std::ops::Range<usize>,
        _checkpoint: (),
        _source_bearing: bool,
    ) {
    }
    fn capture(
        &mut self,
        _cell: &std::ops::Range<usize>,
        _window: std::ops::Range<usize>,
        _destination: usize,
    ) -> bool {
        true
    }
}
impl TableRecipeSink
    for (
        &mut super::conversion::Joined,
        &mut super::conversion::Layout,
        &mut Vec<provenance::Run>,
    )
{
    type Checkpoint = super::conversion::Checkpoint;
    fn cell_start(&self) -> usize {
        self.2.len()
    }
    fn cell_window(&self, start: usize) -> std::ops::Range<usize> {
        start..self.2.len()
    }
    fn copy(&mut self, copy: provenance::Run, proof: &[provenance::Run]) {
        super::conversion::push_emission_slice(self.2, copy, proof);
    }
    fn admit(&mut self, conversion: &super::conversion::Conversion, start: usize) {
        self.0.admit(conversion, start);
    }
    fn checkpoint(&self) -> Self::Checkpoint {
        self.1.checkpoint()
    }
    fn rollback(&mut self, checkpoint: Self::Checkpoint) {
        self.1.rollback(checkpoint);
    }
    fn register(
        &mut self,
        window: std::ops::Range<usize>,
        checkpoint: Self::Checkpoint,
        source_bearing: bool,
    ) {
        self.1.register_since(window, checkpoint, source_bearing);
    }
    fn capture(
        &mut self,
        cell: &std::ops::Range<usize>,
        window: std::ops::Range<usize>,
        destination: usize,
    ) -> bool {
        let copies = &self.2[cell.clone()];
        if !self.0.covers_window(copies, window.clone()) {
            return false;
        }
        self.0
            .capture_window_with::<true>(copies, window, destination, self.1);
        true
    }
}

#[allow(clippy::too_many_arguments)] // The snapshot joins the existing shared conversion inputs.
fn wrap_table_cell<const MAPPED: bool, R: TableRecipeSink>(
    theme: &'static faces::ResolvedTheme,
    content: &str,
    width: usize,
    sources: &[provenance::Run],
    mapped: &mut Vec<provenance::Run>,
    (blank, converted_start): (bool, usize),
    recipe: &mut R,
    row_limit: Option<usize>,
) -> Vec<String> {
    if row_limit == Some(0) {
        return Vec::new();
    }
    let link_style = theme.face(faces::LINK).ansi;
    // Each glyph holds an index into `styles`, which grows only when the
    // active SGR style changes, so no string is copied per character.
    let mut styles: Vec<String> = vec![String::new()];
    let mut glyphs: Vec<(&str, usize, usize)> = Vec::new();
    let mut previous_char = '\0';
    let mut previous_end = usize::MAX;
    let mut rest = content;
    let mut style = String::new();
    let mut style_index = 0;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix("\x1b[")
            && let Some(end) = after.find('m')
        {
            let escape = &rest[..end + 3];
            if escape == "\x1b[0m" {
                style.clear();
            } else {
                style.push_str(escape);
            }
            rest = &rest[end + 3..];
            if styles[style_index] != style {
                style_index = styles
                    .iter()
                    .position(|known| *known == style)
                    .unwrap_or_else(|| {
                        styles.push(style.clone());
                        styles.len() - 1
                    });
            }
            continue;
        }
        let ch = rest.chars().next().unwrap();
        let at = content.len() - rest.len();
        let end = at + ch.len_utf8();
        // Keep an emoji sequence together as one glyph when its parts are
        // adjacent in `content`; only joined sequences pay for string width.
        if continues_glyph(previous_char, ch) && previous_end == at && !glyphs.is_empty() {
            let (previous, _, width) = glyphs.last_mut().unwrap();
            let start =
                pere_text::checked_substr_range(content, previous, "previous borrows from content")
                    .start;
            *previous = &content[start..end];
            *width = visible_width(previous);
        } else {
            glyphs.push((&content[at..end], style_index, ch.width().unwrap_or(0)));
        }
        previous_char = ch;
        previous_end = end;
        rest = &content[end..];
    }
    let is_space = |glyph: &str| glyph.starts_with(char::is_whitespace);
    let mut rows = Vec::<Vec<(&str, usize, usize)>>::new();
    let mut current = Vec::<(&str, usize, usize)>::new();
    let mut columns = 0;
    for glyph in glyphs {
        let char_width = glyph.2;
        if columns + char_width > width && !current.is_empty() {
            if let Some(split) = current.iter().rposition(|(glyph, _, _)| is_space(glyph)) {
                if split > 0 {
                    let mut carry = current.split_off(split + 1);
                    current.pop();
                    rows.push(std::mem::take(&mut current));
                    let leading = carry
                        .iter()
                        .take_while(|(glyph, _, _)| is_space(glyph))
                        .count();
                    carry.drain(..leading);
                    current = carry;
                    columns = current.iter().map(|(_, _, width)| width).sum();
                } else {
                    rows.push(std::mem::take(&mut current));
                    columns = 0;
                }
            } else {
                rows.push(std::mem::take(&mut current));
                columns = 0;
            }
            if row_limit.is_some_and(|limit| rows.len() >= limit) {
                break;
            }
            if columns + char_width > width && !current.is_empty() {
                rows.push(std::mem::take(&mut current));
                columns = 0;
            }
            if row_limit.is_some_and(|limit| rows.len() >= limit) {
                break;
            }
        }
        if current.is_empty() && is_space(glyph.0) {
            continue;
        }
        columns += char_width;
        current.push(glyph);
    }
    if (!current.is_empty() || rows.is_empty()) && row_limit.is_none_or(|limit| rows.len() < limit)
    {
        rows.push(current);
    }
    let mut previous_ended_link = false;
    let mut written = 0;
    rows.into_iter()
        .map(|row| {
            let mut rendered = String::new();
            let mut active = "";
            let continues_link = previous_ended_link
                && row
                    .first()
                    .is_some_and(|(_, style, _)| styles[*style].contains(link_style));
            previous_ended_link = row
                .last()
                .is_some_and(|(_, style, _)| styles[*style].contains(link_style));
            for (index, (ch, style, _)) in row.iter().enumerate() {
                let style = styles[*style].as_str();
                if style != active {
                    if !active.is_empty() {
                        let first = mapped.len();
                        provenance::appearance_if::<MAPPED>(&mut rendered, mapped, "\x1b[0m");
                        for run in &mut mapped[first..] {
                            run.rendered.start += written;
                            run.rendered.end += written;
                        }
                    }
                    if index == 0 && continues_link {
                        let first = mapped.len();
                        provenance::appearance_if::<MAPPED>(
                            &mut rendered,
                            mapped,
                            &style.replacen(link_style, theme.link_continuation(), 1),
                        );
                        for run in &mut mapped[first..] {
                            run.rendered.start += written;
                            run.rendered.end += written;
                        }
                    } else {
                        let first = mapped.len();
                        provenance::appearance_if::<MAPPED>(&mut rendered, mapped, style);
                        for run in &mut mapped[first..] {
                            run.rendered.start += written;
                            run.rendered.end += written;
                        }
                    }
                    active = style;
                }
                if MAPPED {
                    let source = pere_text::checked_substr_range(
                        content,
                        ch,
                        "character borrows from content",
                    )
                    .start;
                    let copy = provenance::Run {
                        kind: provenance::Kind::Copied,
                        rendered: written + rendered.len()..written + rendered.len() + ch.len(),
                        source: source..source + ch.len(),
                    };
                    let first = mapped.len();
                    let boundary = copy.rendered.start;
                    provenance::compose_classified(mapped, &[copy], sources);
                    recipe.copy(
                        provenance::Run {
                            kind: provenance::Kind::Copied,
                            rendered: boundary..boundary + ch.len(),
                            source: converted_start + source..converted_start + source + ch.len(),
                        },
                        &mapped[first..],
                    );
                }
                rendered.push_str(ch);
            }
            if MAPPED && row.is_empty() && blank {
                let copy = provenance::Run {
                    kind: provenance::Kind::Copied,
                    rendered: written..written,
                    source: 0..0,
                };
                provenance::compose_classified(mapped, &[copy], sources);
                recipe.copy(
                    provenance::Run {
                        kind: provenance::Kind::Copied,
                        rendered: written..written,
                        source: converted_start..converted_start,
                    },
                    &[],
                );
            }
            if !active.is_empty() {
                let first = mapped.len();
                provenance::appearance_if::<MAPPED>(&mut rendered, mapped, "\x1b[0m");
                for run in &mut mapped[first..] {
                    run.rendered.start += written;
                    run.rendered.end += written;
                }
            }
            written += rendered.len();
            rendered
        })
        .collect()
}

/// A table line's rows. A coloured render adds the links and anchors they
/// draw to `drawn`, in the order the rows show them.
#[cfg(test)]
#[allow(clippy::too_many_arguments)] // Each is one input of the row.
pub(super) fn render_table_row<const MAPPED: bool>(
    line: &str,
    offset: usize,
    widths: &[usize],
    markup: Markup<'_>,
    color: bool,
    decorations: Decorations,
    labels: &StableHashMap<String, String>,
    output: (&mut Vec<Drawn>, &mut Vec<provenance::Run>),
    recipes: Option<(
        &mut super::conversion::Joined,
        &mut super::conversion::Layout,
        &mut Vec<provenance::Run>,
    )>,
) -> Vec<String> {
    render_table_row_with_budget::<MAPPED>(
        line,
        offset,
        widths,
        markup,
        color,
        decorations,
        labels,
        output,
        recipes,
        None,
    )
}

#[allow(clippy::too_many_arguments)] // Same table emitter with an optional row limit.
pub(super) fn render_table_row_with_budget<const MAPPED: bool>(
    line: &str,
    offset: usize,
    widths: &[usize],
    markup: Markup<'_>,
    color: bool,
    decorations: Decorations,
    labels: &StableHashMap<String, String>,
    output: (&mut Vec<Drawn>, &mut Vec<provenance::Run>),
    recipes: Option<(
        &mut super::conversion::Joined,
        &mut super::conversion::Layout,
        &mut Vec<provenance::Run>,
    )>,
    row_limit: Option<usize>,
) -> Vec<String> {
    if row_limit == Some(0) {
        return Vec::new();
    }
    match recipes {
        Some((joined, layout, scratch)) if MAPPED && joined.enabled() => {
            joined.clear();
            scratch.clear();
            let rows = render_table_row_with::<MAPPED, _>(
                line,
                offset,
                widths,
                markup,
                color,
                decorations,
                labels,
                output,
                (&mut *joined, layout, &mut *scratch),
                row_limit,
            );
            joined.clear();
            scratch.clear();
            rows
        }
        _ => render_table_row_with::<MAPPED, _>(
            line,
            offset,
            widths,
            markup,
            color,
            decorations,
            labels,
            output,
            NoTableRecipes,
            row_limit,
        ),
    }
}

#[allow(clippy::too_many_arguments)] // One emitter with a statically selected recipe sink.
fn render_table_row_with<const MAPPED: bool, R: TableRecipeSink>(
    line: &str,
    offset: usize,
    widths: &[usize],
    markup: Markup<'_>,
    color: bool,
    decorations: Decorations,
    labels: &StableHashMap<String, String>,
    output: (&mut Vec<Drawn>, &mut Vec<provenance::Run>),
    mut recipes: R,
    row_limit: Option<usize>,
) -> Vec<String> {
    let theme = markup.theme;
    let (drawn, mapped) = output;
    mapped.clear();
    let plain = decorations.is_plain();
    let trimmed = line.trim();
    let Some(mut cells) = table_cells(line, offset, markup) else {
        let checkpoint = recipes.checkpoint();
        let (left, dash, cross, right) = if plain {
            ("|", "-", "+", "|")
        } else {
            ("├", "─", "┼", "┤")
        };
        let mut out = String::new();
        if color {
            table_chrome::<MAPPED>(
                &mut out,
                mapped,
                theme.face(faces::ORG_TABLE_BORDER).ansi,
                true,
                0,
            );
        }
        table_chrome::<MAPPED>(&mut out, mapped, left, false, 0);
        for (index, width) in widths.iter().enumerate() {
            if index > 0 {
                table_chrome::<MAPPED>(&mut out, mapped, cross, false, 0);
            }
            provenance::decoration_repeat_if::<MAPPED>(&mut out, mapped, dash, width + 2);
        }
        table_chrome::<MAPPED>(&mut out, mapped, right, false, 0);
        if color {
            table_chrome::<MAPPED>(&mut out, mapped, "\x1b[0m", true, 0);
        }
        if MAPPED && super::conversion::Conversion::validates(&out, mapped, line, offset) {
            recipes.register(0..out.len(), checkpoint, false);
        } else {
            recipes.rollback(checkpoint);
        }
        return vec![out];
    };
    let mut cell_offset = offset + line.find('|').unwrap_or(0) + 1;
    let mut wrapped = Vec::new();
    // Each cell's links as it drew them, taken as its rows are written.
    let mut cell_drawn = Vec::new();
    let mut converted_start = 0;
    for (index, width) in widths.iter().enumerate() {
        let source_cell = cells.next();
        let cell = source_cell.unwrap_or("");
        let blank = source_cell.is_some() && cell.trim().is_empty();
        let leading = cell.len() - cell.trim_start().len();
        let mut links = Vec::new();
        let mut cell_runs = Vec::new();
        let mut normalized_runs = Vec::new();
        let mut content = super::inline_text_mapped::<MAPPED>(
            &untab(cell.trim()),
            cell_offset + leading,
            markup,
            color,
            labels,
            "",
            (&mut links, &mut cell_runs),
        );
        if MAPPED {
            provenance::table_tabs(
                &cell_runs,
                cell.trim(),
                cell_offset + leading,
                &mut normalized_runs,
            );
        }
        if MAPPED && blank {
            provenance::blank_if::<MAPPED>(
                &mut normalized_runs,
                0,
                cell_offset + leading..cell_offset + leading,
            );
        }
        if !links.is_empty() {
            cell_drawn.push((index, links, 0));
        }
        let mut conversion = super::conversion::Conversion::default();
        if MAPPED {
            let operations =
                conversion.append(&content, &normalized_runs, 0..content.len(), line, offset);
            if let Some(operations) = operations {
                if source_cell.is_some() {
                    recipes.admit(&conversion, converted_start);
                }
                content.clear();
                conversion.write_at(line, offset, operations, &mut content);
            }
        }
        let right_align = cell.trim().bytes().any(|byte| byte.is_ascii_digit())
            && cell
                .trim()
                .chars()
                .all(|ch| ch.is_ascii_digit() || matches!(ch, '.' | '-' | '+' | ',' | '%'));
        let mut wrapped_runs = Vec::new();
        let recipe_start = recipes.cell_start();
        let rows = wrap_table_cell::<MAPPED, _>(
            theme,
            &content,
            *width,
            &normalized_runs,
            &mut wrapped_runs,
            (blank, converted_start),
            &mut recipes,
            row_limit,
        );
        let recipe_slices = recipes.cell_window(recipe_start);
        let mut starts = Vec::new();
        if MAPPED {
            let mut start = 0;
            for row in &rows {
                starts.push(start);
                start += row.len();
            }
        }
        wrapped.push((rows, right_align, wrapped_runs, starts, recipe_slices));
        // Distinct cell domains cannot lend a neighboring lease to an empty
        // anchor or to a cell whose admission failed.
        converted_start += content.len() + 1;
        cell_offset += cell.len() + 1;
    }
    debug_assert!(trimmed.starts_with('|'));
    let height = wrapped
        .iter()
        .map(|(lines, _, _, _, _)| lines.len())
        .max()
        .unwrap_or(1);
    let mut written = 0;
    (0..height)
        .map(|row| {
            let checkpoint = recipes.checkpoint();
            let mut proved = true;
            let first = mapped.len();
            let mut out = String::new();
            table_border::<MAPPED>(
                theme,
                &mut out,
                mapped,
                if plain && !color { "|" } else { "│" },
                false,
                color,
                written,
            );
            for (index, width) in widths.iter().enumerate() {
                let (lines, right_align, cell_runs, starts, recipe_slices) = &wrapped[index];
                let content = lines.get(row).map(String::as_str).unwrap_or("");
                if let Some((_, links, next)) =
                    cell_drawn.iter_mut().find(|(cell, _, _)| *cell == index)
                {
                    take_cell_drawn(theme, content, links, next, drawn);
                }
                let padding = width.saturating_sub(visible_width(content));
                table_chrome::<MAPPED>(&mut out, mapped, " ", false, written);
                if *right_align {
                    table_chrome::<MAPPED>(&mut out, mapped, &" ".repeat(padding), false, written);
                }
                if MAPPED && row < lines.len() {
                    let start = starts[row];
                    proved &= recipes.capture(
                        recipe_slices,
                        start..start + content.len(),
                        written + out.len(),
                    );
                    provenance::compose_classified(
                        mapped,
                        &[provenance::Run {
                            kind: provenance::Kind::Copied,
                            rendered: written + out.len()..written + out.len() + content.len(),
                            source: start..start + content.len(),
                        }],
                        cell_runs,
                    );
                }
                out.push_str(content);
                if !*right_align {
                    table_chrome::<MAPPED>(&mut out, mapped, &" ".repeat(padding), false, written);
                }
                table_chrome::<MAPPED>(&mut out, mapped, " ", false, written);
                table_border::<MAPPED>(
                    theme,
                    &mut out,
                    mapped,
                    if plain && !color { "|" } else { "│" },
                    index + 1 < widths.len(),
                    color,
                    written,
                );
            }
            if MAPPED {
                for run in &mut mapped[first..] {
                    run.rendered.start -= written;
                    run.rendered.end -= written;
                }
                let valid =
                    super::conversion::Conversion::validates(&out, &mapped[first..], line, offset);
                for run in &mut mapped[first..] {
                    run.rendered.start += written;
                    run.rendered.end += written;
                }
                if !valid {
                    mapped.truncate(first);
                    recipes.rollback(checkpoint);
                } else if proved {
                    recipes.register(
                        written..written + out.len(),
                        checkpoint,
                        mapped[first..].iter().any(|run| run.kind.has_source()),
                    );
                } else {
                    recipes.rollback(checkpoint);
                }
            }
            written += out.len();
            out
        })
        .collect()
}

/// Centered tables fill the available row by extending their last column.
pub(super) fn expand_centered_table(widths: &mut [usize], available: usize) {
    let budget = available.saturating_sub(3 * widths.len() + 1);
    let used = widths.iter().sum::<usize>();
    if let Some(last) = widths.last_mut() {
        *last += budget.saturating_sub(used);
    }
}

#[cfg(test)]
mod tests;
