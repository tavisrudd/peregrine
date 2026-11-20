use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Terminal columns of `text`, skipping SGR escapes. Text between escapes,
/// tabs and other ASCII controls is measured as one string, so emoji joined
/// by ZWJ, keycaps and variation selectors count as the glyph a terminal
/// draws; an all-ASCII stretch counts a column per byte. Controls are zero.
pub(crate) fn visible_width(text: &str) -> usize {
    let bytes = text.as_bytes();
    if let Some(count) = ascii_sgr_width(bytes) {
        return count;
    }
    let mut count = 0;
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            0x1b => {
                index += 1;
                if bytes.get(index) == Some(&b'[') {
                    while index < bytes.len() && bytes[index] != b'm' {
                        index += 1;
                    }
                    index += 1;
                }
            }
            b'\t' => {
                count += pere_text::tab_width(count);
                index += 1;
            }
            byte if byte < 0x20 || byte == 0x7f => index += 1,
            _ => {
                let end = bytes[index..]
                    .iter()
                    .position(|byte| *byte < 0x20 || *byte == 0x7f)
                    .map_or(bytes.len(), |relative| index + relative);
                count += stretch_width(&text[index..end]);
                index = end;
            }
        }
    }
    count
}

/// The width of text that is printable ASCII and complete SGR escapes only
/// (the shape of most rendered rows), in one pass over its bytes; `None`
/// for anything else, which `visible_width` measures in full.
fn ascii_sgr_width(bytes: &[u8]) -> Option<usize> {
    let mut count = 0;
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            0x1b => {
                if bytes.get(index + 1) != Some(&b'[') {
                    return None;
                }
                index += 2;
                while *bytes.get(index)? != b'm' {
                    index += 1;
                }
            }
            0x20..=0x7e => count += 1,
            _ => return None,
        }
        index += 1;
    }
    Some(count)
}

/// Width of text without controls. ASCII counts a column per byte; each
/// non-ASCII run is measured as a string together with one ASCII neighbour
/// on each side (a keycap `1` + U+FE0F, or a digit after a ZWJ), and runs
/// separated by a single ASCII byte are measured together. Two adjacent
/// printable ASCII bytes never join, so this equals the whole-string width.
fn stretch_width(stretch: &str) -> usize {
    if stretch.is_ascii() {
        return stretch.len();
    }
    let bytes = stretch.as_bytes();
    let mut count = 0;
    let mut index = 0;
    while index < bytes.len() {
        let Some(relative) = bytes[index..].iter().position(|byte| !byte.is_ascii()) else {
            count += bytes.len() - index;
            break;
        };
        let run = index + relative;
        let start = if run > index { run - 1 } else { run };
        count += start - index;
        let mut end = run;
        loop {
            while end < bytes.len() && !bytes[end].is_ascii() {
                end += 1;
            }
            if end + 1 < bytes.len() && !bytes[end + 1].is_ascii() {
                end += 1;
            } else {
                end = (end + 1).min(bytes.len());
                break;
            }
        }
        count += terminal_text_width(&stretch[start..end]);
        index = end;
    }
    count
}

/// Width of printable text under the terminal's presentation policy.
/// A text selector does not narrow an emoji base that already occupies two cells.
fn terminal_text_width(text: &str) -> usize {
    let mut width = UnicodeWidthStr::width(text);
    if text.contains('\u{fe0e}') {
        let mut previous = ' ';
        for ch in text.chars() {
            if ch == '\u{fe0e}' && previous.width() == Some(2) {
                let mut pair = [0; 8];
                let len = previous.encode_utf8(&mut pair).len();
                ch.encode_utf8(&mut pair[len..]);
                if std::str::from_utf8(&pair[..len + 3]).is_ok_and(|pair| pair.width() == 1) {
                    width += 1;
                }
            }
            previous = ch;
        }
    }
    width
}

/// Incremental geometry shared by row indexing and cell painting. Escape
/// parsing, styles, clipping and source-boundary admission remain with callers.
#[derive(Clone, Copy)]
pub(crate) struct GlyphColumns {
    origin: usize,
    column: usize,
    previous: char,
    last: Option<GlyphLead>,
}
#[derive(Clone, Copy)]
struct GlyphLead {
    column: usize,
    base: Option<char>,
    width: usize,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GlyphAdvance {
    Cell { start: usize, width: usize },
    Append { start: usize, widened: bool },
    Ignore,
}
impl GlyphColumns {
    pub(crate) fn new(origin: usize) -> Self {
        Self {
            origin,
            column: origin,
            previous: ' ',
            last: None,
        }
    }
    pub(crate) fn column(&self) -> usize {
        self.column
    }
    pub(crate) fn allows_ascii_run(&self) -> bool {
        self.previous != '\u{200d}'
    }
    pub(crate) fn ascii_run(&mut self, len: usize, last: u8) {
        debug_assert!(len > 0 && (b' '..=b'~').contains(&last));
        self.column += len;
        self.last = Some(GlyphLead {
            column: self.column - 1,
            base: Some(char::from(last)),
            width: 1,
        });
        self.previous = ' ';
    }
    pub(crate) fn tab(&mut self, limit: usize) {
        self.column +=
            pere_text::tab_width(self.column - self.origin).min(limit.saturating_sub(self.column));
        self.last = None;
    }
    // This shared scalar step sits inside both hot loops. Inlining preserves
    // caller ASCII knowledge and avoids materializing the cursor per call.
    #[inline(always)]
    pub(crate) fn push(&mut self, ch: char) -> GlyphAdvance {
        if dropped_control(ch) {
            return GlyphAdvance::Ignore;
        }
        let width = UnicodeWidthChar::width(ch).unwrap_or(0);
        let joined = continues_glyph(self.previous, ch);
        self.previous = ch;
        if let Some(last) = &mut self.last
            && (width == 0 || joined)
        {
            let widened =
                ch == '\u{fe0f}' && last.width == 1 && last.base.is_some_and(emoji_presentation);
            if widened {
                last.width = 2;
                self.column += 1;
            }
            last.base = None;
            return GlyphAdvance::Append {
                start: last.column,
                widened,
            };
        }
        if width == 0 {
            return GlyphAdvance::Ignore;
        }
        let start = self.column;
        self.column += width;
        self.last = Some(GlyphLead {
            column: start,
            base: Some(ch),
            width,
        });
        GlyphAdvance::Cell { start, width }
    }
}

/// The controls Canvas discards rather than placing in a cell.
fn dropped_control(ch: char) -> bool {
    matches!(ch, '\0'..='\x1f' | '\x7f'..='\u{9f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

fn emoji_presentation(base: char) -> bool {
    let mut pair = [0; 8];
    let len = base.encode_utf8(&mut pair).len();
    '\u{fe0f}'.encode_utf8(&mut pair[len..]);
    std::str::from_utf8(&pair[..len + 3]).is_ok_and(|pair| pair.width() == 2)
}

/// Whether `ch` joins the glyph before it: a zero-width joiner, a variation
/// selector or an emoji skin-tone modifier.
fn joins_previous(ch: char) -> bool {
    matches!(
        ch,
        '\u{200d}' | '\u{fe0e}' | '\u{fe0f}' | '\u{1f3fb}'..='\u{1f3ff}'
    )
}

/// Whether `ch`, right after `previous`, continues the glyph `previous`
/// belongs to: it joins by itself, or `previous` is a zero-width joiner.
pub(crate) fn continues_glyph(previous: char, ch: char) -> bool {
    joins_previous(ch) || previous == '\u{200d}'
}

/// Byte length of the glyph at the start of `text`: its first character and
/// the characters that join it (`continues_glyph` and zero-width marks). Measure it with
/// `visible_width`, which applies the same terminal presentation policy to
/// complete glyphs and whole strings.
pub(crate) fn glyph_len(text: &str) -> usize {
    let mut chars = text.chars();
    let Some(first) = chars.next() else { return 0 };
    let mut len = first.len_utf8();
    let mut previous = first;
    for ch in chars {
        if !continues_glyph(previous, ch)
            && (ch.is_control() || UnicodeWidthChar::width(ch) != Some(0))
        {
            break;
        }
        len += ch.len_utf8();
        previous = ch;
    }
    len
}

#[cfg(test)]
mod tests;
