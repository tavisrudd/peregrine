//! Width-only line breaking. Strategies see measured glyph boundaries, never
//! modes, source positions, syntax or windows. Projection applies their breaks
//! once; drawing consumes the resulting rows without strategy dispatch.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WrapStyle {
    Character,
    Word,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct WrapOptions {
    pub(super) style: WrapStyle,
    /// Repeat the original leading indentation on continuation rows.
    pub(super) indent: bool,
    /// Extra hanging indentation beyond the physical line's leading spaces.
    pub(super) extra_indent: usize,
    /// Absolute cap; narrow windows additionally cap indentation at one third.
    pub(super) max_indent: usize,
}

impl WrapOptions {
    pub(super) const CHARACTER: Self = Self {
        style: WrapStyle::Character,
        indent: false,
        extra_indent: 0,
        max_indent: 0,
    };

    pub(super) fn wrapper(self) -> &'static dyn LineWrapper {
        match self.style {
            WrapStyle::Character => &CharacterWrapper,
            WrapStyle::Word => &WordWrapper,
        }
    }

    pub(super) fn continuation_indent(self, leading: usize, width: usize) -> usize {
        if self.indent {
            leading
                .saturating_add(self.extra_indent)
                .min(self.max_indent)
                .min(width / 3)
        } else {
            0
        }
    }
}

impl Default for WrapOptions {
    fn default() -> Self {
        Self {
            style: WrapStyle::Word,
            indent: true,
            extra_indent: 2,
            max_indent: 20,
        }
    }
}

/// A measured glyph end, carrying whether a word may finish at this boundary.
/// Indices address whole glyphs, including joined and combining sequences.
pub(super) struct BreakOpportunity {
    pub(super) word_end: bool,
    pub(super) byte_end: usize,
}

/// Replaceable line-breaking policy. `hard_end` is the last fitting glyph
/// boundary (exclusive); at least one glyph is always consumed. Display text
/// and legal byte boundaries let adapters use external line-breaking libraries
/// without mode knowledge or source-position access. A strategy may
/// choose an earlier boundary, without dropping text or changing glyph widths.
pub(super) trait LineWrapper: Sync {
    fn break_at(
        &self,
        text: &str,
        opportunities: &[BreakOpportunity],
        first: usize,
        hard_end: usize,
    ) -> usize;
}

struct CharacterWrapper;

impl LineWrapper for CharacterWrapper {
    fn break_at(&self, _: &str, _: &[BreakOpportunity], _: usize, hard_end: usize) -> usize {
        hard_end
    }
}

struct WordWrapper;

impl LineWrapper for WordWrapper {
    fn break_at(
        &self,
        text: &str,
        opportunities: &[BreakOpportunity],
        first: usize,
        hard_end: usize,
    ) -> usize {
        opportunities[first..hard_end]
            .iter()
            .rposition(|opportunity| {
                opportunity.word_end && text.is_char_boundary(opportunity.byte_end)
            })
            .map_or(hard_end, |offset| first + offset + 1)
    }
}
