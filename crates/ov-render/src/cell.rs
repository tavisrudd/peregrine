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
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(C)]
pub struct StyledCell {
    pub glyph: u32,
    pub arena: GlyphArenaId,
    pub fg: ColorId,
    pub bg: ColorId,
    pub attrs: u16,
    pub flags: u16,
}

const _: () = assert!(std::mem::size_of::<BaseCell>() == 12);
const _: () = assert!(std::mem::size_of::<StyledCell>() == 16);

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
