//! Named UI faces used by both ANSI rows and composed source cells.
//! The current theme is static; render configuration can later resolve these
//! names once when a theme changes, outside the frame path.

use ov_render::Face;

pub(super) struct FaceSpec {
    pub fg: [u8; 3],
    pub bg: Option<[u8; 3]>,
    pub attrs: u16,
    pub ansi: &'static str,
}

/// The modeline band. Only the background and overline are used: segments
/// set their own foreground, so `fg` is not part of its ANSI string.
pub(super) const MODELINE_BAR: FaceSpec = FaceSpec {
    fg: [231, 231, 231],
    bg: Some([34, 34, 34]),
    attrs: Face::OVERLINE,
    ansi: "\x1b[48;2;34;34;34m\x1b[53m",
};

pub(super) const MODELINE_DIRECTORY: FaceSpec = FaceSpec {
    fg: [160, 160, 160],
    bg: None,
    attrs: 0,
    ansi: "\x1b[38;2;160;160;160m",
};

pub(super) const MODELINE_FILENAME: FaceSpec = FaceSpec {
    fg: [231, 231, 231],
    bg: None,
    attrs: Face::BOLD,
    ansi: "\x1b[1;38;2;231;231;231m",
};

macro_rules! modeline_icon_face {
    ($name:ident, $red:literal, $green:literal, $blue:literal) => {
        pub(super) const $name: FaceSpec = FaceSpec {
            fg: [$red, $green, $blue],
            bg: None,
            attrs: 0,
            ansi: concat!(
                "\x1b[38;2;",
                stringify!($red),
                ";",
                stringify!($green),
                ";",
                stringify!($blue),
                "m"
            ),
        };
    };
}

modeline_icon_face!(MODELINE_ICON_ORG, 197, 123, 219);
modeline_icon_face!(MODELINE_ICON_MARKDOWN, 84, 166, 219);
modeline_icon_face!(MODELINE_ICON_RUST, 222, 143, 74);
modeline_icon_face!(MODELINE_ICON_PYTHON, 113, 166, 218);
modeline_icon_face!(MODELINE_ICON_JAVASCRIPT, 219, 193, 89);
modeline_icon_face!(MODELINE_ICON_TYPESCRIPT, 90, 153, 215);
modeline_icon_face!(MODELINE_ICON_JSON, 195, 179, 89);
modeline_icon_face!(MODELINE_ICON_TOML, 174, 174, 174);
modeline_icon_face!(MODELINE_ICON_ELISP, 157, 116, 198);
modeline_icon_face!(MODELINE_ICON_OTHER, 164, 164, 164);

pub(super) const FILE_PICKER_DIRECTORY_NEAR: FaceSpec = FaceSpec {
    fg: [199, 199, 199],
    bg: None,
    attrs: 0,
    ansi: "\x1b[38;2;199;199;199m",
};

pub(super) const FILE_PICKER_DIRECTORY_MIDDLE: FaceSpec = FaceSpec {
    fg: [181, 181, 181],
    bg: None,
    attrs: 0,
    ansi: "\x1b[38;2;181;181;181m",
};

pub(super) const FILE_PICKER_DIRECTORY_FAR: FaceSpec = FaceSpec {
    fg: [163, 163, 163],
    bg: None,
    attrs: 0,
    ansi: "\x1b[38;2;163;163;163m",
};

pub(super) const FILE_PICKER_DIRECTORY_DISTANT: FaceSpec = FaceSpec {
    fg: [154, 154, 154],
    bg: None,
    attrs: 0,
    ansi: "\x1b[38;2;154;154;154m",
};

/// The current line's background, on both the cell and the ANSI row path.
/// Only the background is used.
pub(super) const SELECTED_LINE: FaceSpec = FaceSpec {
    fg: [231, 231, 231],
    bg: Some([38, 38, 38]),
    attrs: 0,
    ansi: "\x1b[48;2;38;38;38m",
};

/// The current line's background while an incremental search is active.
/// Only the background is used.
pub(super) const SEARCH_SELECTED_LINE: FaceSpec = FaceSpec {
    fg: [231, 231, 231],
    bg: Some([48, 48, 48]),
    attrs: 0,
    ansi: "\x1b[48;2;48;48;48m",
};

/// The background under a hovered link on ANSI rows. Only the background is
/// used; the link keeps its own foreground.
pub(super) const LINK_HOVER: FaceSpec = FaceSpec {
    fg: [231, 231, 231],
    bg: Some([64, 61, 57]),
    attrs: 0,
    ansi: "\x1b[48;2;64;61;57m",
};

pub(super) const SEARCH_MATCH: FaceSpec = FaceSpec {
    fg: [223, 223, 223],
    bg: Some([56, 122, 167]),
    attrs: Face::BOLD,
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Faces whose ANSI string sets only the background and attributes.
    const BACKGROUND_ONLY: [&str; 4] = [
        "MODELINE_BAR",
        "SELECTED_LINE",
        "SEARCH_SELECTED_LINE",
        "LINK_HOVER",
    ];

    /// The colours and attributes an ANSI string sets.
    fn parse(ansi: &str) -> (Option<[u8; 3]>, Option<[u8; 3]>, u16) {
        let (mut fg, mut bg, mut attrs) = (None, None, 0);
        for sequence in ansi.split("\x1b[").filter(|part| !part.is_empty()) {
            let params: Vec<u8> = sequence
                .strip_suffix('m')
                .expect("SGR only")
                .split(';')
                .map(|param| param.parse().unwrap())
                .collect();
            let mut index = 0;
            while index < params.len() {
                match params[index] {
                    38 | 48 => {
                        let colour = [params[index + 2], params[index + 3], params[index + 4]];
                        if params[index] == 38 {
                            fg = Some(colour);
                        } else {
                            bg = Some(colour);
                        }
                        index += 5;
                        continue;
                    }
                    1 => attrs |= Face::BOLD,
                    4 => attrs |= Face::UNDERLINE,
                    53 => attrs |= Face::OVERLINE,
                    other => panic!("unexpected SGR {other}"),
                }
                index += 1;
            }
        }
        (fg, bg, attrs)
    }

    #[test]
    fn ansi_strings_match_their_face_fields() {
        let faces: &[(&str, &FaceSpec)] = &[
            ("MODELINE_BAR", &MODELINE_BAR),
            ("MODELINE_DIRECTORY", &MODELINE_DIRECTORY),
            ("MODELINE_FILENAME", &MODELINE_FILENAME),
            ("MODELINE_ICON_ORG", &MODELINE_ICON_ORG),
            ("MODELINE_ICON_MARKDOWN", &MODELINE_ICON_MARKDOWN),
            ("MODELINE_ICON_RUST", &MODELINE_ICON_RUST),
            ("MODELINE_ICON_PYTHON", &MODELINE_ICON_PYTHON),
            ("MODELINE_ICON_JAVASCRIPT", &MODELINE_ICON_JAVASCRIPT),
            ("MODELINE_ICON_TYPESCRIPT", &MODELINE_ICON_TYPESCRIPT),
            ("MODELINE_ICON_JSON", &MODELINE_ICON_JSON),
            ("MODELINE_ICON_TOML", &MODELINE_ICON_TOML),
            ("MODELINE_ICON_ELISP", &MODELINE_ICON_ELISP),
            ("MODELINE_ICON_OTHER", &MODELINE_ICON_OTHER),
            ("FILE_PICKER_DIRECTORY_NEAR", &FILE_PICKER_DIRECTORY_NEAR),
            (
                "FILE_PICKER_DIRECTORY_MIDDLE",
                &FILE_PICKER_DIRECTORY_MIDDLE,
            ),
            ("FILE_PICKER_DIRECTORY_FAR", &FILE_PICKER_DIRECTORY_FAR),
            (
                "FILE_PICKER_DIRECTORY_DISTANT",
                &FILE_PICKER_DIRECTORY_DISTANT,
            ),
            ("SELECTED_LINE", &SELECTED_LINE),
            ("SEARCH_SELECTED_LINE", &SEARCH_SELECTED_LINE),
            ("LINK_HOVER", &LINK_HOVER),
            ("SEARCH_MATCH", &SEARCH_MATCH),
            ("SEARCH_CURRENT_MATCH", &SEARCH_CURRENT_MATCH),
            ("SEARCH_LINE", &SEARCH_LINE),
            ("SEARCH_WRAPPED_LINE", &SEARCH_WRAPPED_LINE),
            ("SEARCH_MARKER", &SEARCH_MARKER),
        ];
        for &(name, face) in faces {
            let (fg, bg, attrs) = parse(face.ansi);
            if BACKGROUND_ONLY.contains(&name) {
                assert_eq!(fg, None, "{name} sets a foreground");
            } else {
                assert_eq!(fg, Some(face.fg), "{name} foreground");
            }
            assert_eq!(bg, face.bg, "{name} background");
            assert_eq!(attrs, face.attrs, "{name} attributes");
        }
    }
}
