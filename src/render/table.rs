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

fn table_cells(line: &str) -> Option<std::str::Split<'_, char>> {
    let trimmed = line.trim();
    let inner = trimmed.strip_prefix('|')?.strip_suffix('|')?;
    if table_rule(trimmed) {
        return None;
    }
    Some(inner.split('|'))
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
            if let Some(cells) = table_cells(line) {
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
            let budget = available
                .saturating_sub(indent)
                .saturating_sub(3 * widths.len() + 1);
            let used = widths.iter().sum::<usize>();
            if let Some(last) = widths.last_mut() {
                *last += budget.saturating_sub(used);
            }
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

fn wrap_table_cell(content: &str, width: usize) -> Vec<String> {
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
                        rendered.push_str("\x1b[0m");
                    }
                    if index == 0 && continues_link {
                        rendered.push_str(&style.replacen(
                            link_style,
                            faces::link_continuation(),
                            1,
                        ));
                    } else {
                        rendered.push_str(style);
                    }
                    active = style;
                }
                rendered.push_str(ch);
            }
            if !active.is_empty() {
                rendered.push_str("\x1b[0m");
            }
            rendered
        })
        .collect()
}

/// A table line's rows. A coloured render adds the links and anchors they
/// draw to `drawn`, in the order the rows show them.
#[allow(clippy::too_many_arguments)] // Each is one input of the row.
pub(super) fn render_table_row(
    line: &str,
    offset: usize,
    widths: &[usize],
    markup: Markup<'_>,
    color: bool,
    decorations: Decorations,
    labels: &StableHashMap<String, String>,
    drawn: &mut Vec<Drawn>,
) -> Vec<String> {
    let plain = decorations.is_plain();
    let border = if color {
        &format!("{}│\x1b[0m", faces::ORG_TABLE_BORDER)
    } else if plain {
        "|"
    } else {
        "│"
    };
    let trimmed = line.trim();
    if table_cells(line).is_none() {
        let separator = if color {
            faces::ORG_TABLE_BORDER.ansi
        } else {
            ""
        };
        let reset = if color { "\x1b[0m" } else { "" };
        let (left, dash, cross, right) = if plain {
            ("|", "-", "+", "|")
        } else {
            ("├", "─", "┼", "┤")
        };
        return vec![format!(
            "{separator}{left}{}{right}{reset}",
            widths
                .iter()
                .map(|width| dash.repeat(width + 2))
                .collect::<Vec<_>>()
                .join(cross)
        )];
    }
    let mut cells = table_cells(line).expect("checked above");
    let mut cell_offset = offset + line.find('|').unwrap_or(0) + 1;
    let mut wrapped = Vec::new();
    // Each cell's links as it drew them, taken as its rows are written.
    let mut cell_drawn = Vec::new();
    for (index, width) in widths.iter().enumerate() {
        let cell = cells.next().unwrap_or("");
        let leading = cell.len() - cell.trim_start().len();
        let mut links = Vec::new();
        let content = inline_text(
            &untab(cell.trim()),
            cell_offset + leading,
            markup,
            color,
            labels,
            "",
            &mut links,
        );
        if !links.is_empty() {
            cell_drawn.push((index, links, 0));
        }
        let right_align = cell.trim().bytes().any(|byte| byte.is_ascii_digit())
            && cell
                .trim()
                .chars()
                .all(|ch| ch.is_ascii_digit() || matches!(ch, '.' | '-' | '+' | ',' | '%'));
        wrapped.push((wrap_table_cell(&content, *width), right_align));
        cell_offset += cell.len() + 1;
    }
    debug_assert!(trimmed.starts_with('|'));
    let height = wrapped
        .iter()
        .map(|(lines, _)| lines.len())
        .max()
        .unwrap_or(1);
    (0..height)
        .map(|row| {
            let mut out = String::from(border);
            for (index, width) in widths.iter().enumerate() {
                let (lines, right_align) = &wrapped[index];
                let content = lines.get(row).map(String::as_str).unwrap_or("");
                if let Some((_, links, next)) =
                    cell_drawn.iter_mut().find(|(cell, _, _)| *cell == index)
                {
                    take_cell_drawn(content, links, next, drawn);
                }
                let padding = width.saturating_sub(visible_width(content));
                out.push(' ');
                if *right_align {
                    out.push_str(&" ".repeat(padding));
                }
                out.push_str(content);
                if !*right_align {
                    out.push_str(&" ".repeat(padding));
                }
                out.push(' ');
                out.push_str(border);
            }
            out
        })
        .collect()
}
