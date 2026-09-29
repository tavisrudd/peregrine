//! RETIRING: the ANSI string row path.
//!
//! Rows other than plain ASCII source rows are painted as ANSI strings: the
//! current-line and hover backgrounds, the link landing pulse, search match
//! highlights and clipping all edit escape sequences in place. The cell path
//! (`ov-render`, used by `source_view::cell_row`) paints the same faces
//! from `faces`. By user decision (window plan, decision-ansi-retirement)
//! every row moves to the cell-diff presenter in the next render milestone,
//! which deletes this module; do not add row kinds or faces here. Colours
//! come from `faces` so the two paths cannot drift.

use super::{faces, match_ranges, strip_ansi, LinkPulse};
use crate::render::visible_width;
use std::time::Instant;
use unicode_width::UnicodeWidthChar;

pub(super) const HL_LINE_BACKGROUND: &str = faces::SELECTED_LINE.ansi;

pub(super) const LINK_HOVER_BACKGROUND: &str = faces::LINK_HOVER.ansi;

pub(super) fn paint_hl_line(text: &str, width: usize) -> String {
    paint_background_line(text, width, HL_LINE_BACKGROUND)
}

pub(super) fn paint_link_pulse(
    text: &str,
    pulse: &LinkPulse,
    now: Instant,
    selected: bool,
) -> String {
    let plain = strip_ansi(text);
    let (from, to) = if pulse.needle.is_empty() {
        let trimmed = plain.trim_end();
        let content = trimmed.trim_start();
        if content.is_empty() {
            return text.to_owned();
        }
        (
            visible_width(&trimmed[..trimmed.len() - content.len()]),
            visible_width(trimmed),
        )
    } else {
        let Some(start) = plain.find(&pulse.needle) else {
            return text.to_owned();
        };
        let from = visible_width(&plain[..start]);
        (from, from + visible_width(&pulse.needle))
    };
    let background = pulse.background(now, selected);
    paint_span_background(
        text,
        from,
        to,
        &background,
        if selected {
            HL_LINE_BACKGROUND
        } else {
            "\x1b[49m"
        },
        Some(pulse.strength(now)),
    )
}

pub(super) fn paint_link_hover(
    text: &str,
    from: usize,
    to: usize,
    restore_background: &str,
) -> String {
    paint_span_background(
        text,
        from,
        to,
        LINK_HOVER_BACKGROUND,
        restore_background,
        None,
    )
}

pub(super) fn paint_span_background(
    text: &str,
    from: usize,
    to: usize,
    background: &str,
    restore_background: &str,
    pulse_strength: Option<f32>,
) -> String {
    let mut output = String::with_capacity(text.len() + 64);
    let mut chars = text.chars().peekable();
    let mut column = 0;
    let mut hovering = false;
    let mut source_foreground = None;
    let mut foreground_adjusted = false;
    while let Some(ch) = chars.next() {
        if ch == '\x1b' && chars.peek() == Some(&'[') {
            let mut sequence = String::from("\x1b[");
            chars.next();
            for code in chars.by_ref() {
                sequence.push(code);
                if code == 'm' {
                    break;
                }
            }
            output.push_str(&sequence);
            update_truecolor_foreground(&sequence, &mut source_foreground);
            if hovering {
                output.push_str(background);
                foreground_adjusted =
                    write_pulse_foreground(&mut output, source_foreground, pulse_strength);
            }
            continue;
        }
        if !hovering && column == from {
            output.push_str(background);
            foreground_adjusted =
                write_pulse_foreground(&mut output, source_foreground, pulse_strength);
            hovering = true;
        }
        output.push(ch);
        column += ch.width().unwrap_or(0);
        if hovering && column >= to {
            output.push_str(restore_background);
            if foreground_adjusted {
                if let Some([red, green, blue]) = source_foreground {
                    output.push_str(&format!("\x1b[38;2;{red};{green};{blue}m"));
                }
            }
            hovering = false;
        }
    }
    output
}

fn update_truecolor_foreground(sequence: &str, foreground: &mut Option<[u8; 3]>) {
    let Some(params) = sequence
        .strip_prefix("\x1b[")
        .and_then(|s| s.strip_suffix('m'))
    else {
        return;
    };
    let mut values = params.split(';');
    while let Some(value) = values.next() {
        match value {
            "" | "0" | "39" => *foreground = None,
            "38" => {
                if values.next() == Some("2") {
                    let color = [values.next(), values.next(), values.next()];
                    if let [Some(red), Some(green), Some(blue)] = color {
                        *foreground = red
                            .parse()
                            .ok()
                            .zip(green.parse().ok())
                            .zip(blue.parse().ok())
                            .map(|((red, green), blue)| [red, green, blue]);
                    }
                } else {
                    *foreground = None;
                }
            }
            _ if value
                .parse::<u8>()
                .is_ok_and(|code| (30..=37).contains(&code) || (90..=97).contains(&code)) =>
            {
                *foreground = None;
            }
            _ => {}
        }
    }
}

fn write_pulse_foreground(
    output: &mut String,
    foreground: Option<[u8; 3]>,
    strength: Option<f32>,
) -> bool {
    let Some(([red, green, blue], strength)) = foreground.zip(strength) else {
        return false;
    };
    if strength <= 0.0 || blue <= red.saturating_add(25) || blue <= green.saturating_add(20) {
        return false;
    }
    let lighten = |original: u8, target: f32| {
        (f32::from(original) + (target - f32::from(original)) * strength).round() as u8
    };
    let color = [
        lighten(red, 235.0),
        lighten(green, 242.0),
        lighten(blue, 255.0),
    ];
    output.push_str(&format!(
        "\x1b[38;2;{};{};{}m",
        color[0], color[1], color[2]
    ));
    true
}

pub(super) fn paint_background_line(text: &str, width: usize, background: &str) -> String {
    let mut out = String::from(background);
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        out.push(ch);
        if ch == '\x1b' && chars.peek() == Some(&'[') {
            out.push(chars.next().unwrap());
            let mut code = String::new();
            for digit in chars.by_ref() {
                out.push(digit);
                if digit == 'm' {
                    break;
                }
                code.push(digit);
            }
            if code.is_empty() || code == "0" {
                out.push_str(background);
            }
        }
    }
    out.push_str(&" ".repeat(width.saturating_sub(visible_width(text))));
    out.push_str("\x1b[0m");
    out
}

/// Clip styled text to `max_width` columns. CSI sequences pass through with
/// zero width, ending at their final byte. OSC, DCS, APC, PM and SOS strings
/// (for example `delta` hyperlinks) are dropped whole, so clipping can never
/// leave one unterminated; any other escape is dropped with its next character.
pub(super) fn clip_ansi(text: &str, max_width: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            match chars.peek() {
                Some('[') => {
                    out.push(ch);
                    out.push(chars.next().unwrap());
                    for code in chars.by_ref() {
                        out.push(code);
                        if ('\x40'..='\x7e').contains(&code) {
                            break;
                        }
                    }
                }
                Some(']' | 'P' | '_' | '^' | 'X') => {
                    chars.next();
                    while let Some(code) = chars.next() {
                        if code == '\x07' {
                            break;
                        }
                        if code == '\x1b' {
                            if chars.peek() == Some(&'\\') {
                                chars.next();
                            }
                            break;
                        }
                    }
                }
                Some(_) => {
                    chars.next();
                }
                None => {}
            }
            continue;
        }
        if ch == '\t' {
            let spaces = (8 - used % 8).min(max_width.saturating_sub(used));
            out.extend(std::iter::repeat_n(' ', spaces));
            used += spaces;
            if used == max_width {
                break;
            }
            continue;
        }
        if ch == '\r' {
            continue;
        }
        if ch == '\n' {
            break;
        }
        let width = ch.width().unwrap_or(0);
        if used + width > max_width {
            break;
        }
        out.push(ch);
        used += width;
    }
    out.push_str("\x1b[0m");
    out
}

pub(super) fn highlight_matches(text: &str, query: &str, selected: bool) -> String {
    if query.is_empty() {
        return text.to_owned();
    }
    let plain = strip_ansi(text);
    let Some(mut ranges) = match_ranges(&plain, query) else {
        return text.to_owned();
    };
    let mut folded = Vec::new();
    let mut positions = Vec::new();
    for (index, ch) in plain.chars().enumerate() {
        for lower in ch.to_lowercase() {
            folded.push(lower);
            positions.push(index);
        }
    }
    for token in query.split_whitespace() {
        let needle: Vec<char> = token.chars().flat_map(char::to_lowercase).collect();
        for (index, window) in folded.windows(needle.len()).enumerate() {
            if window == needle {
                ranges.push((positions[index], positions[index + needle.len() - 1] + 1));
            }
        }
    }
    highlight_ranges(text, ranges, selected)
}

pub(super) fn highlight_ranges(
    text: &str,
    mut ranges: Vec<(usize, usize)>,
    selected: bool,
) -> String {
    if ranges.is_empty() {
        return text.to_owned();
    }
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (start, end) in ranges {
        if let Some(last) = merged.last_mut() {
            if start <= last.1 {
                last.1 = last.1.max(end);
                continue;
            }
        }
        merged.push((start, end));
    }
    let ranges = merged;
    let overlay = if selected {
        faces::SEARCH_CURRENT_MATCH.ansi
    } else {
        faces::SEARCH_MATCH.ansi
    };
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    let mut position = 0;
    let mut active = false;
    let mut style = String::new();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' && chars.peek() == Some(&'[') {
            let mut sequence = String::from("\x1b[");
            chars.next();
            for code in chars.by_ref() {
                sequence.push(code);
                if code == 'm' {
                    break;
                }
            }
            out.push_str(&sequence);
            if sequence == "\x1b[0m" {
                style.clear();
            } else {
                style.push_str(&sequence);
            }
            if active {
                out.push_str(overlay);
            }
            continue;
        }
        if ranges.iter().any(|(from, _)| *from == position) {
            out.push_str(overlay);
            active = true;
        }
        out.push(ch);
        position += 1;
        if ranges.iter().any(|(_, end)| *end == position) {
            out.push_str("\x1b[0m");
            out.push_str(&style);
            active = false;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipping_skips_osc_hyperlinks_whole() {
        // A delta hyperlink around the file name, clipped inside the link.
        let source =
            "\x1b[34m\x1b]8;;file:///repo/src/main.rs\x1b\\src/main.rs\x1b]8;;\x1b\\\x1b[0m tail";
        let clipped = super::clip_ansi(source, 6);
        assert_eq!(strip_ansi(&clipped), "src/ma");
        assert!(!clipped.contains("\x1b]"));
        assert!(!clipped.contains("file://"));
        let titled = super::clip_ansi("a\x1b]2;PWNED\x07b\x1b(0c\x1b[2Kd", 10);
        // ESC ( is dropped with its next character, as the row backstop does.
        assert_eq!(titled, "ab0c\x1b[2Kd\x1b[0m");
    }

    #[test]
    fn clipping_tsv_row_expands_tabs_before_terminal_output() {
        let source = "\x1b[32mround\torder\tbackend\tvery-long-value\r\x1b[0m";
        let clipped = super::clip_ansi(source, 24);
        assert!(!clipped.contains('\t'));
        assert!(!clipped.contains('\r'));
        assert!(super::visible_width(&clipped) <= 24);
        assert!(clipped.contains("round   order"));
    }

    #[test]
    fn search_highlight_preserves_existing_color_escapes() {
        let line = "\x1b[1mBanana\x1b[0m bread";
        let result = highlight_matches(line, "banana bread", true);
        assert!(result.contains("\x1b[48;2;139;0;0m\x1b[38;2;255;255;255mBanana"));
        assert!(result.contains("\x1b[0m\x1b[1m"));
        assert!(result.contains("\x1b[48;2;139;0;0m\x1b[38;2;255;255;255mbread"));
        let repeated = highlight_matches("banana banana", "banana", false);
        assert_eq!(
            repeated
                .matches("\x1b[48;2;56;122;167m\x1b[38;2;223;223;223m\x1b[1m")
                .count(),
            2
        );
    }

    #[test]
    fn link_hover_preserves_text_and_link_color() {
        let line = "before \x1b[38;2;81;175;239mLink\x1b[0m after";
        let painted = paint_link_hover(line, 7, 11, "\x1b[49m");
        assert_eq!(strip_ansi(&painted), strip_ansi(line));
        assert!(painted.contains("\x1b[38;2;81;175;239m\x1b[48;2;64;61;57m"));
        assert!(painted.contains("\x1b[49m"));
    }
}
