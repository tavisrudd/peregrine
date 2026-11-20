//! Shared syntax assets used by document and source highlighting.

pub(crate) mod singular_syntax;

use crate::faces::SyntaxTheme;
use syntect::highlighting::Theme;

/// The colours of syntax theme `theme`, loaded from bat's theme set the
/// first time and kept with the handle.
pub(crate) fn syntax_theme_colours(theme: SyntaxTheme) -> &'static Theme {
    theme.colours(|name| {
        bat::assets::HighlightingAssets::from_binary()
            .get_theme(name)
            .clone()
    })
}
