//! Shared syntax assets used by document and source highlighting.

pub(crate) mod singular_syntax;

use crate::faces::{DEFAULT_SYNTAX_THEME, SyntaxTheme};
use bat::assets::HighlightingAssets;
use std::sync::OnceLock;
use syntect::highlighting::{Theme, ThemeSet};

/// The colours of syntax theme `theme`, loaded from bat's theme set the
/// first time and kept with the handle.
pub(crate) fn syntax_theme_colours(theme: SyntaxTheme) -> &'static Theme {
    theme.colours(|name| HighlightingAssets::from_binary().get_theme(name).clone())
}

/// The shared default colours, unpacked once for documents and source views.
static DEFAULT_THEMES: OnceLock<ThemeSet> = OnceLock::new();

pub(crate) fn default_syntax_theme() -> &'static Theme {
    &DEFAULT_THEMES.get_or_init(ThemeSet::load_defaults).themes[DEFAULT_SYNTAX_THEME]
}

pub(crate) fn default_syntax_theme_is_loaded() -> bool {
    DEFAULT_THEMES.get().is_some()
}
