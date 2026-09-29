//! Named UI faces: the one table of interface colours. The canvas applies a
//! face's fields to cells; the few labels still composed as styled text use
//! its `ansi` string, which `face!` builds from the same literals, so the
//! two can never disagree. The current theme is static; render
//! configuration can later resolve these names once when a theme changes,
//! outside the frame path.

use ov_render::Face;

pub(super) struct FaceSpec {
    pub fg: Option<[u8; 3]>,
    pub bg: Option<[u8; 3]>,
    pub attrs: u16,
    /// The SGR sequence that selects this face in styled text.
    pub ansi: &'static str,
}

macro_rules! face {
    ($(#[$doc:meta])* $name:ident, fg($r:literal, $g:literal, $b:literal)) => {
        $(#[$doc])*
        pub(super) const $name: FaceSpec = FaceSpec {
            fg: Some([$r, $g, $b]),
            bg: None,
            attrs: 0,
            ansi: concat!("\x1b[38;2;", $r, ";", $g, ";", $b, "m"),
        };
    };
    ($(#[$doc:meta])* $name:ident, fg($r:literal, $g:literal, $b:literal), bold) => {
        $(#[$doc])*
        pub(super) const $name: FaceSpec = FaceSpec {
            fg: Some([$r, $g, $b]),
            bg: None,
            attrs: Face::BOLD,
            ansi: concat!("\x1b[1;38;2;", $r, ";", $g, ";", $b, "m"),
        };
    };
    ($(#[$doc:meta])* $name:ident, bg($r:literal, $g:literal, $b:literal)) => {
        $(#[$doc])*
        pub(super) const $name: FaceSpec = FaceSpec {
            fg: None,
            bg: Some([$r, $g, $b]),
            attrs: 0,
            ansi: concat!("\x1b[48;2;", $r, ";", $g, ";", $b, "m"),
        };
    };
    ($(#[$doc:meta])* $name:ident, bg($r:literal, $g:literal, $b:literal), overline) => {
        $(#[$doc])*
        pub(super) const $name: FaceSpec = FaceSpec {
            fg: None,
            bg: Some([$r, $g, $b]),
            attrs: Face::OVERLINE,
            ansi: concat!("\x1b[48;2;", $r, ";", $g, ";", $b, "m\x1b[53m"),
        };
    };
    ($(#[$doc:meta])* $name:ident,
     fg($r:literal, $g:literal, $b:literal), bg($br:literal, $bg:literal, $bb:literal)) => {
        $(#[$doc])*
        pub(super) const $name: FaceSpec = FaceSpec {
            fg: Some([$r, $g, $b]),
            bg: Some([$br, $bg, $bb]),
            attrs: 0,
            ansi: concat!(
                "\x1b[38;2;", $r, ";", $g, ";", $b, "m",
                "\x1b[48;2;", $br, ";", $bg, ";", $bb, "m"
            ),
        };
    };
    ($(#[$doc:meta])* $name:ident,
     fg($r:literal, $g:literal, $b:literal), bg($br:literal, $bg:literal, $bb:literal), bold) => {
        $(#[$doc])*
        pub(super) const $name: FaceSpec = FaceSpec {
            fg: Some([$r, $g, $b]),
            bg: Some([$br, $bg, $bb]),
            attrs: Face::BOLD,
            ansi: concat!(
                "\x1b[38;2;", $r, ";", $g, ";", $b, "m\x1b[1m",
                "\x1b[48;2;", $br, ";", $bg, ";", $bb, "m"
            ),
        };
    };
}

face!(
    /// The modeline band. Segments set their own foreground.
    MODELINE_BAR, bg(34, 34, 34), overline
);
face!(MODELINE_DIRECTORY, fg(160, 160, 160));
face!(MODELINE_FILENAME, fg(231, 231, 231), bold);
face!(MODELINE_ICON_ORG, fg(197, 123, 219));
face!(MODELINE_ICON_MARKDOWN, fg(84, 166, 219));
face!(MODELINE_ICON_RUST, fg(222, 143, 74));
face!(MODELINE_ICON_PYTHON, fg(113, 166, 218));
face!(MODELINE_ICON_JAVASCRIPT, fg(219, 193, 89));
face!(MODELINE_ICON_TYPESCRIPT, fg(90, 153, 215));
face!(MODELINE_ICON_JSON, fg(195, 179, 89));
face!(MODELINE_ICON_TOML, fg(174, 174, 174));
face!(MODELINE_ICON_ELISP, fg(157, 116, 198));
face!(MODELINE_ICON_OTHER, fg(164, 164, 164));

face!(
    /// The breadcrumb header band.
    HEADER, bg(17, 17, 17)
);

face!(FILE_PICKER_DIRECTORY_NEAR, fg(199, 199, 199));
face!(FILE_PICKER_DIRECTORY_MIDDLE, fg(181, 181, 181));
face!(FILE_PICKER_DIRECTORY_FAR, fg(163, 163, 163));
face!(FILE_PICKER_DIRECTORY_DISTANT, fg(154, 154, 154));

face!(
    /// The current line's background.
    SELECTED_LINE, bg(38, 38, 38)
);
face!(
    /// The current line's background while an incremental search is active.
    SEARCH_SELECTED_LINE, bg(48, 48, 48)
);
face!(
    /// The background under a hovered link; the link keeps its foreground.
    LINK_HOVER, bg(64, 61, 57)
);
face!(SEARCH_MATCH, fg(223, 223, 223), bg(56, 122, 167), bold);
face!(SEARCH_CURRENT_MATCH, fg(255, 255, 255), bg(139, 0, 0));
face!(SEARCH_LINE, fg(125, 128, 136));
face!(SEARCH_WRAPPED_LINE, fg(219, 181, 89));
face!(SEARCH_MARKER, fg(84, 166, 219));
face!(
    /// A minibuffer prompt's label.
    SEARCH_PROMPT, fg(194, 155, 185)
);
face!(
    /// The minibuffer, echo area and picker result rows.
    SEARCH_RESULT, bg(14, 14, 14)
);
face!(
    /// The selected picker result and the selected tree row while searching.
    SEARCH_SELECTED_RESULT, bg(24, 24, 24)
);
