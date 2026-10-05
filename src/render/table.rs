//! Org and Markdown tables: column layout per table group, cell wrapping
//! and row painting.

use super::{
    block_at, continues_glyph, excluded_overlaps, inline_text, take_cell_drawn, untab,
    visible_width, Decorations, Drawn, Markup, OrgStructure, StableHashMap,
};
use crate::tui::faces;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Whether a table row is an Org rule such as `|---+---|` or `|---|---|`.
/// The Markdown projection rewrites GitHub delimiter rows into this form.
fn table_rule(line: &str) -> bool {
    line.trim().starts_with("|-")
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
                super::LITERAL_CODE | super::LITERAL_ESCAPED | super::LITERAL_TEXT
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
}

const _: () = assert!(std::mem::size_of::<TableGroup>() == 3 * std::mem::size_of::<usize>());

#[derive(Default)]
pub(super) struct TableArena {
    pub(super) rows: Vec<usize>,
    pub(super) groups: Vec<TableGroup>,
    pub(super) widths: Vec<usize>,
}

pub(super) fn table_layouts(
    source: &str,
    structure: &OrgStructure,
    labels: &StableHashMap<String, String>,
    render_width: usize,
    center_width: usize,
    plain: bool,
) -> TableArena {
    let mut layouts = TableArena::default();
    let mut group = Vec::new();
    let mut widths_scratch = Vec::<usize>::new();
    let mut mins_scratch = Vec::<usize>::new();
    let mut offset = 0;
    let excluded = &structure.excluded;
    let markup = structure.markup().plain(plain);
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
        fit_table_widths(widths, mins, available.saturating_sub(indent));
        if centered {
            expand_centered_table(widths, available.saturating_sub(indent));
        }
        let width_start = layouts.widths.len();
        let width_len = widths.len();
        layouts.widths.extend_from_slice(widths);
        layouts.rows.extend(group.drain(..).map(|(start, _)| start));
        layouts.groups.push(TableGroup {
            end_row: layouts.rows.len(),
            width_start,
            width_len,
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
        if !hidden
            && !in_source
            && (table_rule(line)
                || (line.trim_start().starts_with('|') && line.trim_end().ends_with('|')))
        {
            group.push((offset, line));
        }
        offset = end;
    }
    flush_group(&mut group, in_center);
    layouts
}

fn table_chrome<const MAPPED: bool>(
    out: &mut String,
    mapped: &mut Vec<super::provenance::Run>,
    text: &str,
    appearance: bool,
    base: usize,
) {
    let first = mapped.len();
    if appearance {
        super::provenance::appearance_if::<MAPPED>(out, mapped, text);
    } else {
        super::provenance::decoration_if::<MAPPED>(out, mapped, text);
    }
    for run in &mut mapped[first..] {
        run.rendered.start += base;
        run.rendered.end += base;
    }
}

fn table_border<const MAPPED: bool>(
    out: &mut String,
    mapped: &mut Vec<super::provenance::Run>,
    glyph: &str,
    color: bool,
    base: usize,
) {
    if color {
        table_chrome::<MAPPED>(out, mapped, faces::ORG_TABLE_BORDER.ansi, true, base);
    }
    table_chrome::<MAPPED>(out, mapped, glyph, false, base);
    if color {
        table_chrome::<MAPPED>(out, mapped, "\x1b[0m", true, base);
    }
}

fn wrap_table_cell<const MAPPED: bool>(
    content: &str,
    width: usize,
    sources: &[super::provenance::Run],
    mapped: &mut Vec<super::provenance::Run>,
) -> Vec<String> {
    let link_style = faces::LINK.ansi;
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
        if let Some(after) = rest.strip_prefix("\x1b[") {
            if let Some(end) = after.find('m') {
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
        }
        let ch = rest.chars().next().unwrap();
        let at = content.len() - rest.len();
        let end = at + ch.len_utf8();
        // Keep an emoji sequence together as one glyph when its parts are
        // adjacent in `content`; only joined sequences pay for string width.
        if continues_glyph(previous_char, ch) && previous_end == at && !glyphs.is_empty() {
            let (previous, _, width) = glyphs.last_mut().unwrap();
            let start = previous.as_ptr() as usize - content.as_ptr() as usize;
            *previous = &content[start..end];
            *width = UnicodeWidthStr::width(*previous);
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
            if columns + char_width > width && !current.is_empty() {
                rows.push(std::mem::take(&mut current));
                columns = 0;
            }
        }
        if current.is_empty() && is_space(glyph.0) {
            continue;
        }
        columns += char_width;
        current.push(glyph);
    }
    if !current.is_empty() || rows.is_empty() {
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
                        super::provenance::appearance_if::<MAPPED>(
                            &mut rendered,
                            mapped,
                            "\x1b[0m",
                        );
                        for run in &mut mapped[first..] {
                            run.rendered.start += written;
                            run.rendered.end += written;
                        }
                    }
                    if index == 0 && continues_link {
                        let first = mapped.len();
                        super::provenance::appearance_if::<MAPPED>(
                            &mut rendered,
                            mapped,
                            &style.replacen(link_style, faces::link_continuation(), 1),
                        );
                        for run in &mut mapped[first..] {
                            run.rendered.start += written;
                            run.rendered.end += written;
                        }
                    } else {
                        let first = mapped.len();
                        super::provenance::appearance_if::<MAPPED>(&mut rendered, mapped, style);
                        for run in &mut mapped[first..] {
                            run.rendered.start += written;
                            run.rendered.end += written;
                        }
                    }
                    active = style;
                }
                if MAPPED {
                    let source = ch.as_ptr() as usize - content.as_ptr() as usize;
                    let copy = super::provenance::Run {
                        kind: super::provenance::Kind::Copied,
                        rendered: written + rendered.len()..written + rendered.len() + ch.len(),
                        source: source..source + ch.len(),
                    };
                    super::provenance::compose_classified(mapped, &[copy], sources);
                }
                rendered.push_str(ch);
            }
            if !active.is_empty() {
                let first = mapped.len();
                super::provenance::appearance_if::<MAPPED>(&mut rendered, mapped, "\x1b[0m");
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
#[allow(clippy::too_many_arguments)] // Each is one input of the row.
pub(super) fn render_table_row<const MAPPED: bool>(
    line: &str,
    offset: usize,
    widths: &[usize],
    markup: Markup<'_>,
    color: bool,
    decorations: Decorations,
    labels: &StableHashMap<String, String>,
    output: (&mut Vec<Drawn>, &mut Vec<super::provenance::Run>),
) -> Vec<String> {
    let (drawn, mapped) = output;
    mapped.clear();
    let plain = decorations.is_plain();
    let trimmed = line.trim();
    let Some(mut cells) = table_cells(line, offset, markup) else {
        let (left, dash, cross, right) = if plain {
            ("|", "-", "+", "|")
        } else {
            ("├", "─", "┼", "┤")
        };
        let mut out = String::new();
        if color {
            table_chrome::<MAPPED>(&mut out, mapped, faces::ORG_TABLE_BORDER.ansi, true, 0);
        }
        table_chrome::<MAPPED>(&mut out, mapped, left, false, 0);
        for (index, width) in widths.iter().enumerate() {
            if index > 0 {
                table_chrome::<MAPPED>(&mut out, mapped, cross, false, 0);
            }
            super::provenance::decoration_repeat_if::<MAPPED>(&mut out, mapped, dash, width + 2);
        }
        table_chrome::<MAPPED>(&mut out, mapped, right, false, 0);
        if color {
            table_chrome::<MAPPED>(&mut out, mapped, "\x1b[0m", true, 0);
        }
        return vec![out];
    };
    let mut cell_offset = offset + line.find('|').unwrap_or(0) + 1;
    let mut wrapped = Vec::new();
    // Each cell's links as it drew them, taken as its rows are written.
    let mut cell_drawn = Vec::new();
    for (index, width) in widths.iter().enumerate() {
        let cell = cells.next().unwrap_or("");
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
            super::provenance::table_tabs(
                &cell_runs,
                cell.trim(),
                cell_offset + leading,
                &mut normalized_runs,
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
        let rows = wrap_table_cell::<MAPPED>(&content, *width, &normalized_runs, &mut wrapped_runs);
        let mut starts = Vec::new();
        if MAPPED {
            let mut start = 0;
            for row in &rows {
                starts.push(start);
                start += row.len();
            }
        }
        wrapped.push((rows, right_align, wrapped_runs, starts));
        cell_offset += cell.len() + 1;
    }
    debug_assert!(trimmed.starts_with('|'));
    let height = wrapped
        .iter()
        .map(|(lines, _, _, _)| lines.len())
        .max()
        .unwrap_or(1);
    let mut written = 0;
    (0..height)
        .map(|row| {
            let first = mapped.len();
            let mut out = String::new();
            table_border::<MAPPED>(
                &mut out,
                mapped,
                if plain && !color { "|" } else { "│" },
                color,
                written,
            );
            for (index, width) in widths.iter().enumerate() {
                let (lines, right_align, cell_runs, starts) = &wrapped[index];
                let content = lines.get(row).map(String::as_str).unwrap_or("");
                if let Some((_, links, next)) =
                    cell_drawn.iter_mut().find(|(cell, _, _)| *cell == index)
                {
                    take_cell_drawn(content, links, next, drawn);
                }
                let padding = width.saturating_sub(visible_width(content));
                table_chrome::<MAPPED>(&mut out, mapped, " ", false, written);
                if *right_align {
                    table_chrome::<MAPPED>(&mut out, mapped, &" ".repeat(padding), false, written);
                }
                if MAPPED {
                    let start = starts.get(row).copied().unwrap_or(0);
                    super::provenance::compose_window_classified(
                        mapped,
                        &[super::provenance::Run {
                            kind: super::provenance::Kind::Copied,
                            rendered: written + out.len()..written + out.len() + content.len(),
                            source: start..start + content.len(),
                        }],
                        cell_runs,
                        written + out.len()..written + out.len() + content.len(),
                        written + out.len(),
                    );
                }
                out.push_str(content);
                if !*right_align {
                    table_chrome::<MAPPED>(&mut out, mapped, &" ".repeat(padding), false, written);
                }
                table_chrome::<MAPPED>(&mut out, mapped, " ", false, written);
                table_border::<MAPPED>(
                    &mut out,
                    mapped,
                    if plain && !color { "|" } else { "│" },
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
mod tests {
    use super::*;
    use crate::document::{Escapes, OutlineDocument};
    use crate::folds::Folds;
    use crate::mode::MARKDOWN_MODE;
    use crate::render::{ParagraphLayout, LITERAL_CODE, LITERAL_ESCAPED};
    use std::path::Path;

    #[test]
    fn shared_table_rows_have_complete_classification_and_source_proof() {
        use crate::render::{conversion::Conversion, provenance::Kind};
        for line in [
            "| *alpha beta gamma* | 12 |",
            "| tab\tvalue | [[file:x][label words]] |",
            "|---+---|",
        ] {
            let structure = super::super::visible_source(line, &crate::folds::Folds::new(), true);
            for color in [false, true] {
                for widths in [[12, 12], [6, 6]] {
                    let mut runs = Vec::new();
                    let rows = render_table_row::<true>(
                        line,
                        0,
                        &widths,
                        structure.markup(),
                        color,
                        Decorations::Terminal,
                        &StableHashMap::default(),
                        (&mut Vec::new(), &mut runs),
                    );
                    let text = rows.concat();
                    assert!(
                        Conversion::validates(&text, &runs, line, 0),
                        "line={line:?}, widths={widths:?}, color={color}"
                    );
                    assert!(runs
                        .iter()
                        .filter(|run| run.kind == Kind::Copied)
                        .all(|run| text.get(run.rendered.clone()) == line.get(run.source.clone())));
                    for omitted in 0..runs.len() {
                        if runs[omitted].rendered.is_empty() {
                            continue;
                        }
                        let mut incomplete = runs.clone();
                        incomplete.remove(omitted);
                        assert!(!Conversion::validates(&text, &incomplete, line, 0));
                    }
                    let (_, allocations) = crate::alloc_count::count_allocations(|| {
                        for _ in 0..32 {
                            assert!(Conversion::validates(&text, &runs, line, 0));
                        }
                    });
                    assert_eq!(allocations, 0);
                }
            }
        }
    }

    #[test]
    fn only_projected_literal_pipes_are_cell_text_without_allocating() {
        let line = "  | | aé\\|b | `x|y` ||  ";
        let escaped = line.find("\\|").unwrap();
        let code = line.find('`').unwrap();
        let spans = [
            (escaped, escaped + 2, LITERAL_ESCAPED),
            (code, code + 5, LITERAL_CODE),
        ];
        let markup = Markup::new(&spans, &[], &[]);
        let cells: Vec<_> = table_cells(line, 0, markup).unwrap().collect();
        assert_eq!(cells, [" ", " aé\\|b ", " `x|y` ", ""]);
        let plain_org = Markup::new(&[], &[], &[]);
        assert_eq!(table_cells(line, 0, plain_org).unwrap().count(), 6);
        let (count, allocations) = crate::alloc_count::count_allocations(|| {
            let mut count = 0;
            for _ in 0..100 {
                count += table_cells(line, 0, markup).unwrap().count();
            }
            count
        });
        assert_eq!(count, 400);
        assert_eq!(allocations, 0);
    }

    #[test]
    fn a_row_never_scans_unrelated_later_markup() {
        let line = "| *one* | two |";
        let mut spans = vec![(2, 7, orgize::SyntaxKind::BOLD)];
        spans.extend((1..100_000).map(|row| {
            (
                row * line.len(),
                row * line.len() + 5,
                orgize::SyntaxKind::BOLD,
            )
        }));
        let markup = Markup::new(&spans, &[], &[]);
        assert_eq!(row_spans(markup, 0, line.len()).len(), 1);
        assert_eq!(table_cells(line, 0, markup).unwrap().count(), 2);
        assert_eq!(row_spans(markup, 99_999 * line.len(), line.len()).len(), 1);
    }

    #[test]
    fn escaped_pipes_keep_columns_source_rows_and_wrapped_link_ownership() {
        let input = "# Earlier\n\nProse.\n\n# Table\n\n\
                     | Form | Meaning |\n|---|---|\n\
                     | aé\\|b and `x \\| y` plus \\|\\| | [alpha beta gamma delta epsilon](https://example.invalid/first) |\n\
                     | [before](https://example.invalid/before) \\| after | [second](https://example.invalid/second) |\n";
        for escapes in [Escapes::Dropped, Escapes::Typed] {
            let document = OutlineDocument::from_source_with(
                &MARKDOWN_MODE,
                input,
                Path::new("missing-fixture.md"),
                escapes,
            );
            let start = document.find("* Table").unwrap();
            let section = document.section(start..document.len());
            for width in [100, 54, 30] {
                let layout = ParagraphLayout {
                    fill_column: width,
                    markdown: true,
                    keywords: None,
                    headings: Default::default(),
                    decorations: Decorations::Terminal,
                };
                let mut view = crate::render::render_view_with_layout(
                    &section,
                    width,
                    true,
                    &Folds::new(),
                    false,
                    layout,
                    section.literals().view(0..section.len()),
                );
                let text = crate::tui::strip_ansi(&view.text);
                let rows: Vec<_> = text.lines().filter(|line| line.contains('│')).collect();
                assert!(rows.iter().any(|line| line.contains("Form")), "{text}");
                assert!(
                    rows.iter().all(|line| line.matches('│').count() == 3),
                    "{text}"
                );
                if escapes == Escapes::Typed {
                    let plain = crate::render::render_view_with_layout(
                        &section,
                        width,
                        false,
                        &Folds::new(),
                        false,
                        layout.with_decorations(Decorations::Plain),
                        section.literals().view(0..section.len()),
                    );
                    assert!(
                        plain.text.contains("aé\\|b and `x \\| y` plus \\|\\|"),
                        "{}",
                        plain.text
                    );
                    assert!(!plain.text.contains("\\ |"), "{}", plain.text);
                } else {
                    assert!(!text.contains('\\'), "{text}");
                    assert!(text.contains("aé|b"), "{text}");
                }
                view.index_rows();
                let targets: Vec<_> = view
                    .drawn
                    .iter()
                    .map(|drawn| drawn.target_text(&section))
                    .collect();
                assert!(
                    targets
                        .iter()
                        .any(|target| target == "https://example.invalid/first"),
                    "{targets:?}"
                );
                assert!(
                    targets
                        .iter()
                        .any(|target| target == "https://example.invalid/before"),
                    "{targets:?}"
                );
                assert!(
                    targets
                        .iter()
                        .any(|target| target == "https://example.invalid/second"),
                    "{targets:?}"
                );
                for target in [
                    "https://example.invalid/first",
                    "https://example.invalid/before",
                    "https://example.invalid/second",
                ] {
                    assert!(
                        view.index
                            .links
                            .iter()
                            .any(|hit| hit.drawn.target_text(&section) == target),
                        "missing indexed target {target}"
                    );
                }
                for hit in &view.index.links {
                    let row = view.plain_row(hit.row);
                    assert!(view.source_lines[hit.row].is_some_and(|line| line == 5 || line == 6));
                    let shown: String = row
                        .chars()
                        .skip(hit.start)
                        .take(hit.end - hit.start)
                        .collect();
                    let shown = shown.trim_start_matches('↳').trim();
                    let target = hit.drawn.target_text(&section);
                    let label = match target.as_str() {
                        "https://example.invalid/first" => "alpha beta gamma delta epsilon",
                        "https://example.invalid/before" => "before",
                        "https://example.invalid/second" => "second",
                        _ => panic!("unexpected target: {target}"),
                    };
                    assert!(
                        !shown.is_empty() && label.contains(shown),
                        "target={target} shown={shown:?} row={row:?}"
                    );
                }
            }
        }
    }
}
