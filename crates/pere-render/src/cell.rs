/// Palette channel IDs resolved by the active theme before painting.
pub type ColorId = u16;
pub type FaceId = u16;
/// A compact generational handle to the byte arena holding a grapheme.
/// Arena reuse must stop before its 16-bit generation wraps.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(transparent)]
pub struct GlyphArenaId(u32);

impl GlyphArenaId {
    pub const fn from_parts(slot: u16, generation: u16) -> Self {
        Self(((generation as u32) << 16) | slot as u32)
    }

    pub const fn slot(self) -> u16 {
        self.0 as u16
    }

    pub const fn generation(self) -> u16 {
        (self.0 >> 16) as u16
    }
}

/// A complete resolved face. Attribute bits are terminal-independent.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(C)]
pub struct Face {
    pub fg: ColorId,
    pub bg: ColorId,
    pub attrs: u16,
}

impl Face {
    /// The terminal's own default colour for a channel, emitted as SGR 39
    /// or 49 rather than as a palette entry. Themes accept it in any face.
    pub const DEFAULT_COLOR: ColorId = ColorId::MAX;
    /// Attribute bits. Every terminal writer maps the same bit to the same
    /// SGR attribute; bits not listed here have no meaning yet.
    pub const BOLD: u16 = 1;
    pub const UNDERLINE: u16 = 1 << 1;
    pub const OVERLINE: u16 = 1 << 2;
    pub const ITALIC: u16 = 1 << 3;
    pub const DIM: u16 = 1 << 4;
    pub const REVERSE: u16 = 1 << 5;
    pub const STRIKE: u16 = 1 << 6;
}

/// A pre-shaped cell in a bounded window segment.
/// `glyph` is an offset in `arena`. Source hit spans live in a separate
/// window-local map and are not copied into terminal cells.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(C)]
pub struct BaseCell {
    pub glyph: u32,
    pub arena: GlyphArenaId,
    pub face: FaceId,
    pub flags: u16,
}

/// The final cell written by the window painter.
#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub struct StyledCell {
    pub glyph: u32,
    pub arena: GlyphArenaId,
    pub fg: ColorId,
    pub bg: ColorId,
    pub attrs: u16,
    pub flags: u16,
}

/// Cells compare as two machine words, which keeps frame diffs a short
/// loop; the result is the same as comparing every field.
impl PartialEq for StyledCell {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.words() == other.words()
    }
}

impl Eq for StyledCell {}

impl StyledCell {
    #[inline]
    fn words(&self) -> (u64, u64) {
        (
            u64::from(self.glyph) | u64::from(self.arena.0) << 32,
            u64::from(self.fg)
                | u64::from(self.bg) << 16
                | u64::from(self.attrs) << 32
                | u64::from(self.flags) << 48,
        )
    }

    /// The first cell of a glyph two columns wide. The next cell in the row
    /// must carry [`Self::WIDE_CONTINUATION`]; the lead holds the glyph and
    /// style for both columns.
    pub const WIDE_LEAD: u16 = 1 << 15;
    /// The second column of a wide glyph. Writers skip it: printing the lead
    /// already advanced the terminal cursor over this column.
    pub const WIDE_CONTINUATION: u16 = 1 << 14;
    /// Print a space in this cell's style and ignore `glyph`. The composer
    /// uses it to replace half of a wide glyph that lost its other half.
    pub const ERASED: u16 = 1 << 13;
    /// Flag bits the crate defines. Callers may use the remaining low bits
    /// for their own per-cell data; `BaseCell::flags` is copied through
    /// painting unchanged, so the same bits apply there.
    pub const RESERVED_FLAGS: u16 = Self::WIDE_LEAD | Self::WIDE_CONTINUATION | Self::ERASED;

    pub const fn is_wide_lead(self) -> bool {
        self.flags & Self::WIDE_LEAD != 0
    }

    pub const fn is_wide_continuation(self) -> bool {
        self.flags & Self::WIDE_CONTINUATION != 0
    }

    /// This cell as a single-column blank in the same colours and attributes.
    pub const fn erased(self) -> Self {
        Self {
            flags: (self.flags & !(Self::WIDE_LEAD | Self::WIDE_CONTINUATION)) | Self::ERASED,
            ..self
        }
    }
}

const _: () = assert!(std::mem::size_of::<BaseCell>() == 12);
const _: () = assert!(std::mem::size_of::<StyledCell>() == 16);

// The terminal presenter's bounded byte/vector comparisons rely on every
// byte being initialized integer data and on byte equality matching Eq.
// Assert every offset as well as the stride: no inter-field or tail padding.
const _: () = {
    use std::mem::{align_of, offset_of, size_of};
    assert!(size_of::<GlyphArenaId>() == 4);
    assert!(align_of::<StyledCell>() == 4);
    assert!(offset_of!(StyledCell, glyph) == 0);
    assert!(offset_of!(StyledCell, arena) == 4);
    assert!(offset_of!(StyledCell, fg) == 8);
    assert!(offset_of!(StyledCell, bg) == 10);
    assert!(offset_of!(StyledCell, attrs) == 12);
    assert!(offset_of!(StyledCell, flags) == 14);
};

/// A channel-specific face change. Higher-priority layers replace only
/// channels named by `mask`, preserving syntax colors in other channels.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(C)]
pub struct StylePatch {
    pub fg: ColorId,
    pub bg: ColorId,
    /// Attribute bits this layer enables.
    pub attrs_set: u16,
    /// Attribute bits this layer disables.
    pub attrs_clear: u16,
    pub mask: u8,
    pub reserved: u8,
}

impl StylePatch {
    pub const FG: u8 = 1;
    pub const BG: u8 = 2;
    pub const COLORS: u8 = Self::FG | Self::BG;

    pub const fn background(bg: ColorId) -> Self {
        Self {
            fg: 0,
            bg,
            attrs_set: 0,
            attrs_clear: 0,
            mask: Self::BG,
            reserved: 0,
        }
    }

    pub const fn foreground(fg: ColorId) -> Self {
        Self {
            fg,
            bg: 0,
            attrs_set: 0,
            attrs_clear: 0,
            mask: Self::FG,
            reserved: 0,
        }
    }

    pub const fn attributes(set: u16, clear: u16) -> Self {
        Self {
            fg: 0,
            bg: 0,
            attrs_set: set,
            attrs_clear: clear,
            mask: 0,
            reserved: 0,
        }
    }

    pub(crate) fn merge(&mut self, upper: Self) {
        if upper.mask & Self::FG != 0 {
            self.fg = upper.fg;
        }
        if upper.mask & Self::BG != 0 {
            self.bg = upper.bg;
        }
        self.attrs_set = (self.attrs_set & !upper.attrs_clear) | upper.attrs_set;
        self.attrs_clear = (self.attrs_clear & !upper.attrs_set) | upper.attrs_clear;
        self.mask |= upper.mask;
    }

    pub(crate) fn apply(self, face: Face) -> Face {
        Face {
            fg: if self.mask & Self::FG != 0 {
                self.fg
            } else {
                face.fg
            },
            bg: if self.mask & Self::BG != 0 {
                self.bg
            } else {
                face.bg
            },
            attrs: (face.attrs | self.attrs_set) & !self.attrs_clear,
        }
    }
}
