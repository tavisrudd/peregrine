//! Shared syntax assets used by document and source highlighting.

pub(crate) mod singular_syntax;

use crate::faces::{DEFAULT_SYNTAX_THEME, SyntaxTheme};
use bat::assets::HighlightingAssets;
use std::sync::OnceLock;
use syntect::highlighting::Theme;

/// The colours of syntax theme `theme`, loaded from bat's theme set the
/// first time and kept with the handle.
pub(crate) fn syntax_theme_colours(theme: SyntaxTheme) -> &'static Theme {
    theme.colours(|name| HighlightingAssets::from_binary().get_theme(name).clone())
}

/// The handle of [`DEFAULT_SYNTAX_THEME`], the theme used when none is
/// configured. It is the same interned handle a configured theme of that
/// name gets, so its colours load once for every path.
pub(crate) fn default_syntax_theme_handle() -> SyntaxTheme {
    static DEFAULT: OnceLock<SyntaxTheme> = OnceLock::new();
    *DEFAULT.get_or_init(|| SyntaxTheme::named(DEFAULT_SYNTAX_THEME))
}

/// The shared default colours for documents, source views and the printer.
pub(crate) fn default_syntax_theme() -> &'static Theme {
    syntax_theme_colours(default_syntax_theme_handle())
}

pub(crate) fn default_syntax_theme_is_loaded() -> bool {
    default_syntax_theme_handle().is_loaded()
}
