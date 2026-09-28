//! Named UI faces used by both ANSI rows and composed source cells.
//! The current theme is static; render configuration can later resolve these
//! names once when a theme changes, outside the frame path.

pub(super) struct FaceSpec {
    pub fg: [u8; 3],
    pub bg: Option<[u8; 3]>,
    pub ansi: &'static str,
}

pub(super) const SEARCH_MATCH: FaceSpec = FaceSpec {
    fg: [107, 208, 231],
    bg: Some([34, 65, 77]),
    ansi: "\x1b[48;2;34;65;77m\x1b[38;2;107;208;231m",
};

pub(super) const SEARCH_CURRENT_MATCH: FaceSpec = FaceSpec {
    fg: [255, 255, 255],
    bg: Some([139, 0, 0]),
    ansi: "\x1b[48;2;139;0;0m\x1b[38;2;255;255;255m",
};

pub(super) const SEARCH_LINE: FaceSpec = FaceSpec {
    fg: [125, 128, 136],
    bg: None,
    ansi: "\x1b[38;2;125;128;136m",
};

pub(super) const SEARCH_WRAPPED_LINE: FaceSpec = FaceSpec {
    fg: [219, 181, 89],
    bg: None,
    ansi: "\x1b[38;2;219;181;89m",
};

pub(super) const SEARCH_MARKER: FaceSpec = FaceSpec {
    fg: [84, 166, 219],
    bg: None,
    ansi: "\x1b[38;2;84;166;219m",
};
