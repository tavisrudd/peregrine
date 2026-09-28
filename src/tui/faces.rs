//! Named UI faces used by both ANSI rows and composed source cells.
//! The current theme is static; render configuration can later resolve these
//! names once when a theme changes, outside the frame path.

pub(super) struct FaceSpec {
    pub fg: [u8; 3],
    pub bg: Option<[u8; 3]>,
    pub attrs: u16,
    pub ansi: &'static str,
}

pub(super) const MODELINE_BAR: FaceSpec = FaceSpec {
    fg: [17, 28, 39],
    bg: Some([81, 175, 239]),
    attrs: 4, // overline
    ansi: "\x1b[48;2;81;175;239m\x1b[53m",
};

pub(super) const MODELINE_DIRECTORY: FaceSpec = FaceSpec {
    fg: [53, 81, 106],
    bg: None,
    attrs: 0,
    ansi: "\x1b[38;2;53;81;106m",
};

pub(super) const MODELINE_FILENAME: FaceSpec = FaceSpec {
    fg: [17, 28, 39],
    bg: None,
    attrs: 1,
    ansi: "\x1b[1;38;2;17;28;39m",
};

pub(super) const MODELINE_ICON: FaceSpec = FaceSpec {
    fg: [17, 28, 39],
    bg: None,
    attrs: 0,
    ansi: "\x1b[38;2;17;28;39m",
};

pub(super) const SEARCH_MATCH: FaceSpec = FaceSpec {
    fg: [223, 223, 223],
    bg: Some([56, 122, 167]),
    attrs: 1,
    ansi: "\x1b[48;2;56;122;167m\x1b[38;2;223;223;223m\x1b[1m",
};

pub(super) const SEARCH_CURRENT_MATCH: FaceSpec = FaceSpec {
    fg: [255, 255, 255],
    bg: Some([139, 0, 0]),
    attrs: 0,
    ansi: "\x1b[48;2;139;0;0m\x1b[38;2;255;255;255m",
};

pub(super) const SEARCH_LINE: FaceSpec = FaceSpec {
    fg: [125, 128, 136],
    bg: None,
    attrs: 0,
    ansi: "\x1b[38;2;125;128;136m",
};

pub(super) const SEARCH_WRAPPED_LINE: FaceSpec = FaceSpec {
    fg: [219, 181, 89],
    bg: None,
    attrs: 0,
    ansi: "\x1b[38;2;219;181;89m",
};

pub(super) const SEARCH_MARKER: FaceSpec = FaceSpec {
    fg: [84, 166, 219],
    bg: None,
    attrs: 0,
    ansi: "\x1b[38;2;84;166;219m",
};
