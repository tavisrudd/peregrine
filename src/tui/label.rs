//! Unicode label fitting and path-aware echo-message elision.

use crate::render::visible_width;
use std::borrow::Cow;
use unicode_width::UnicodeWidthChar;

/// Colour path directory segments by their distance from the basename.
#[cfg(test)]
pub(super) fn color_directory_segments(label: &str) -> String {
    let mut styled = String::new();
    color_directory_segments_into(label, &mut styled);
    styled
}

/// [`color_directory_segments`] into caller-owned storage, which is cleared
/// first, so a drawing loop reuses one buffer for every row.
pub(super) fn color_directory_segments_into(label: &str, styled: &mut String) {
    styled.clear();
    let Some((directory, basename)) = label.rsplit_once('/') else {
        styled.push_str(label);
        return;
    };
    let directory = &label[..directory.len() + 1];
    let segment_count = directory.bytes().filter(|byte| *byte == b'/').count();
    for (index, segment) in directory.split_inclusive('/').enumerate() {
        let face = match segment_count - index - 1 {
            0 => &super::faces::FILE_PICKER_DIRECTORY_NEAR,
            1 => &super::faces::FILE_PICKER_DIRECTORY_MIDDLE,
            2 => &super::faces::FILE_PICKER_DIRECTORY_FAR,
            _ => &super::faces::FILE_PICKER_DIRECTORY_DISTANT,
        };
        styled.push_str(face.ansi);
        styled.push_str(segment);
    }
    styled.push_str("\x1b[0m");
    styled.push_str(basename);
}

/// The byte offset where the kept tail of `label` starts when it does not
/// fit `width` columns beside the leading `…`; `None` when it fits whole.
fn compact_path_cut(label: &str, width: usize) -> Option<usize> {
    if visible_width(label) <= width {
        return None;
    }
    let mut used = 1;
    let mut start = label.len();
    for (index, ch) in label.char_indices().rev() {
        let size = ch.width().unwrap_or(0);
        if used + size > width {
            break;
        }
        start = index;
        used += size;
    }
    Some(start)
}

/// `label` as is when it fits `width` columns, else `…` and its tail.
pub(super) fn compact_path_label(label: &str, width: usize) -> Cow<'_, str> {
    match compact_path_cut(label, width) {
        None => Cow::Borrowed(label),
        Some(start) => Cow::Owned(format!("…{}", &label[start..])),
    }
}

/// [`compact_path_label`] into caller-owned storage, which is cleared first.
pub(super) fn compact_path_label_into(label: &str, width: usize, out: &mut String) {
    out.clear();
    match compact_path_cut(label, width) {
        None => out.push_str(label),
        Some(start) => {
            out.push('…');
            out.push_str(&label[start..]);
        }
    }
}

pub(super) fn label_width(text: &str) -> usize {
    text.chars().map(|ch| ch.width().unwrap_or(0)).sum()
}

pub(super) fn shorten_label(text: &str, max_width: usize) -> String {
    let mut out = String::new();
    LabelFit::of(text, max_width).push(&mut out, text);
    out
}

/// How a label fits in a number of columns: whole, or cut to its first
/// bytes followed by `…`. The one shortening rule of `shorten_label`; a
/// caller that lays out several labels measures fits without building the
/// shortened strings.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum LabelFit {
    Whole {
        width: usize,
    },
    /// The first `end` bytes, then `…` unless the fit is zero columns wide.
    Cut {
        end: usize,
        width: usize,
    },
}

impl LabelFit {
    /// How `text` fits in `max_width` columns.
    pub(super) fn of(text: &str, max_width: usize) -> Self {
        let whole = label_width(text);
        if whole <= max_width {
            return Self::Whole { width: whole };
        }
        if max_width <= 1 {
            return Self::Cut {
                end: 0,
                width: max_width,
            };
        }
        let mut used = 0;
        let mut end = 0;
        for (index, ch) in text.char_indices() {
            let width = ch.width().unwrap_or(0);
            if used + width + 1 > max_width {
                break;
            }
            used += width;
            end = index + ch.len_utf8();
        }
        Self::Cut {
            end,
            width: used + 1,
        }
    }

    pub(super) fn width(self) -> usize {
        match self {
            Self::Whole { width } | Self::Cut { width, .. } => width,
        }
    }

    /// Appends `text` shortened to this fit.
    pub(super) fn push(self, out: &mut String, text: &str) {
        match self {
            Self::Whole { .. } => out.push_str(text),
            Self::Cut { width: 0, .. } => {}
            Self::Cut { end, .. } => {
                out.push_str(&text[..end]);
                out.push('…');
            }
        }
    }
}

/// The narrowest a path-like word is elided to; a shorter result would hide
/// more than it shows.
const MIN_ELIDED_WORD: usize = 8;

/// Append `text` to `output`, fitted to `max_width` columns: the one
/// shortening of every echo message. The middle of the longest path-like
/// word (one containing `/`) becomes `…`, so the reason and the end of the
/// path stay visible. When that word cannot give up enough, the middle of
/// the whole message goes instead, keeping its start and its end; a
/// message with no path-like word ends with `…`. Allocates only when
/// `output` must grow.
pub(super) fn push_elided(output: &mut String, text: &str, max_width: usize) {
    let total = visible_width(text);
    if total <= max_width {
        output.push_str(text);
        return;
    }
    let mut longest: Option<(usize, usize, usize)> = None;
    let mut start = 0;
    for (index, ch) in text
        .char_indices()
        .chain(std::iter::once((text.len(), ' ')))
    {
        if !ch.is_whitespace() {
            continue;
        }
        let word = &text[start..index];
        let width = label_width(word);
        if word.contains('/') && longest.is_none_or(|(_, _, best)| width > best) {
            longest = Some((start, index, width));
        }
        start = index + ch.len_utf8();
    }
    let excess = total - max_width;
    match longest {
        Some((from, to, width)) if width >= excess + MIN_ELIDED_WORD => {
            output.push_str(&text[..from]);
            push_middle_elided(output, &text[from..to], width - excess, 4);
            output.push_str(&text[to..]);
        }
        Some(_) => push_middle_elided(output, text, max_width, 3),
        None => {
            // Cut the end, leaving a column for the ellipsis.
            let mut kept = 0;
            let mut end = 0;
            for (index, ch) in text.char_indices() {
                let step = ch.width().unwrap_or(0);
                if kept + step + 1 > max_width {
                    break;
                }
                kept += step;
                end = index + ch.len_utf8();
            }
            output.push_str(&text[..end]);
            if max_width > 0 {
                output.push('…');
            }
        }
    }
}

/// Append `text` fitted to `width` columns with its middle replaced by `…`:
/// the first `1/head_share` of the columns from the start and the rest
/// from the end.
fn push_middle_elided(output: &mut String, text: &str, width: usize, head_share: usize) {
    if width == 0 {
        return;
    }
    let kept = width - 1;
    let head_width = kept / head_share;
    let tail_width = kept - head_width;
    let mut used = 0;
    for ch in text.chars() {
        let step = ch.width().unwrap_or(0);
        if used + step > head_width {
            break;
        }
        output.push(ch);
        used += step;
    }
    output.push('…');
    let mut tail_start = text.len();
    used = 0;
    for (index, ch) in text.char_indices().rev() {
        let step = ch.width().unwrap_or(0);
        if used + step > tail_width {
            break;
        }
        tail_start = index;
        used += step;
    }
    output.push_str(&text[tail_start..]);
}

#[cfg(test)]
mod tests {
    use super::{compact_path_label, compact_path_label_into, label_width, push_elided, LabelFit};
    use std::borrow::Cow;

    /// The tail-keeping rule as it was written with a `Vec<char>`.
    fn reference_compact(label: &str, width: usize) -> String {
        use unicode_width::UnicodeWidthChar;
        if crate::render::visible_width(label) <= width {
            return label.to_owned();
        }
        let mut used = 1;
        let mut chars = Vec::new();
        for ch in label.chars().rev() {
            let size = ch.width().unwrap_or(0);
            if used + size > width {
                break;
            }
            chars.push(ch);
            used += size;
        }
        let tail: String = chars.into_iter().rev().collect();
        format!("…{tail}")
    }

    #[test]
    fn compact_path_label_keeps_the_tail_and_borrows_when_it_fits() {
        let alphabet = ['a', '/', '界', '\u{301}', '🙂'];
        let mut out = String::from("stale");
        for first in alphabet {
            for second in alphabet {
                for third in alphabet {
                    for fourth in alphabet {
                        let text: String = [first, second, third, fourth].into_iter().collect();
                        for width in 0..=10 {
                            let expected = reference_compact(&text, width);
                            let label = compact_path_label(&text, width);
                            assert_eq!(label, expected, "{text:?}, {width}");
                            assert_eq!(
                                matches!(label, Cow::Borrowed(_)),
                                crate::render::visible_width(&text) <= width,
                                "{text:?}, {width}"
                            );
                            compact_path_label_into(&text, width, &mut out);
                            assert_eq!(out, expected, "{text:?}, {width}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn unicode_fits_preserve_text_and_column_budgets() {
        let alphabet = ['a', '界', '\u{301}', '🙂', ' '];
        for first in alphabet {
            for second in alphabet {
                for third in alphabet {
                    let text: String = [first, second, third].into_iter().collect();
                    for budget in 0..=12 {
                        let fit = LabelFit::of(&text, budget);
                        let mut output = String::from("prefix:");
                        fit.push(&mut output, &text);
                        let fitted = output.strip_prefix("prefix:").unwrap();
                        assert_eq!(label_width(fitted), fit.width(), "{text:?}, {budget}");
                        assert!(fit.width() <= budget, "{text:?}, {budget}");
                        if label_width(&text) <= budget {
                            assert_eq!(fitted, text, "{budget}");
                        } else if budget > 0 {
                            let prefix = fitted.strip_suffix('…').unwrap();
                            assert!(text.starts_with(prefix), "{text:?}, {budget}");
                        } else {
                            assert!(fitted.is_empty());
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn tiny_echo_elision_retains_leading_zero_width_characters() {
        // Echo elision and label fitting have distinct policies at tiny widths.
        // Retain the echo's leading combining characters before its ellipsis.
        for (budget, expected) in [(0, ""), (1, "\u{301}…")] {
            let mut output = String::new();
            push_elided(&mut output, "\u{301}ab", budget);
            assert_eq!(output, expected);
            assert_eq!(label_width(&output), budget);
        }
    }
}
