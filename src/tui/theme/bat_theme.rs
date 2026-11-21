//! The syntax theme the user's own `bat` would pick, read once at start-up
//! as the bottom theme layer (see [`super::load_user_faces`]).
//!
//! bat's library does not read its configuration; only its command line
//! does. This follows the command line's order: `$BAT_OPTS` if set, else
//! the system config file and then the user's, each a list of command-line
//! options; then `BAT_THEME`, `BAT_THEME_DARK` and `BAT_THEME_LIGHT`, which
//! win. The terminal is never queried for its colour scheme, so `auto`
//! (bat's default preference) chooses the dark theme, as the viewer's own
//! faces assume a dark terminal.

use crate::paths::display_home_path;
use bat::theme::env::{BAT_THEME, BAT_THEME_DARK, BAT_THEME_LIGHT};
use bat::theme::{ThemeName, ThemeOptions, ThemePreference, theme};
use std::path::{Path, PathBuf};

#[cfg(test)]
mod tests;

/// The environment variables [`user_bat_theme`] reads, captured once at
/// start-up.
pub(crate) const VARIABLES: &[&str] = &[
    "BAT_OPTS",
    "BAT_CONFIG_PATH",
    "BAT_CONFIG_DIR",
    "XDG_CONFIG_HOME",
    "HOME",
    BAT_THEME,
    BAT_THEME_DARK,
    BAT_THEME_LIGHT,
];

/// A theme name bat's settings chose, and the setting that chose it, for
/// problem reports.
#[derive(Debug, Eq, PartialEq)]
pub(super) struct BatTheme {
    pub name: String,
    pub source: String,
}

/// One theme option's value and where it was set.
type Setting = Option<(String, String)>;

/// The three theme options, each the last one set.
#[derive(Default)]
struct Settings {
    theme: Setting,
    dark: Setting,
    light: Setting,
}

impl Settings {
    fn set(&mut self, flag: &str, value: String, source: &str) {
        let slot = match flag {
            "--theme" => &mut self.theme,
            "--theme-dark" => &mut self.dark,
            "--theme-light" => &mut self.light,
            _ => return,
        };
        *slot = Some((value, source.to_owned()));
    }

    /// The options in `text`, a config file or `$BAT_OPTS`: one or more
    /// shell words per line, `#` lines being comments.
    fn read(&mut self, text: &str, source: &str) {
        let words: Vec<String> = text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .flat_map(shell_words)
            .collect();
        let mut words = words.into_iter();
        while let Some(word) = words.next() {
            if let Some((flag, value)) = word.split_once('=') {
                self.set(flag, value.to_owned(), source);
            } else if matches!(word.as_str(), "--theme" | "--theme-dark" | "--theme-light")
                && let Some(value) = words.next()
            {
                self.set(&word, value, source);
            }
        }
    }
}

/// The theme the user's bat settings choose, or `None` when they set no
/// theme option. `var` reads an environment variable and `read` a file.
pub(super) fn user_bat_theme(
    var: impl Fn(&str) -> Option<String>,
    read: impl Fn(&Path) -> Option<String>,
) -> Option<BatTheme> {
    let mut settings = Settings::default();
    if let Some(opts) = var("BAT_OPTS") {
        settings.read(&opts, "BAT_OPTS");
    } else {
        for path in [Some(PathBuf::from("/etc/bat/config")), config_file(&var)]
            .into_iter()
            .flatten()
        {
            if let Some(text) = read(&path) {
                settings.read(&text, &display_home_path(&path));
            }
        }
    }
    for (flag, name) in [
        ("--theme", BAT_THEME),
        ("--theme-dark", BAT_THEME_DARK),
        ("--theme-light", BAT_THEME_LIGHT),
    ] {
        if let Some(value) = var(name).filter(|value| !value.is_empty()) {
            settings.set(flag, value, name);
        }
    }
    let Settings {
        theme: preference,
        dark,
        light,
    } = settings;
    if preference.is_none() && dark.is_none() && light.is_none() {
        return None;
    }
    let (preference, preference_source) = preference.unzip();
    let preference = match ThemePreference::new(preference.as_deref().unwrap_or("auto")) {
        // No terminal query: `auto` takes the dark theme.
        ThemePreference::Auto(_) => ThemePreference::Dark,
        chosen => chosen,
    };
    let source = match preference {
        ThemePreference::Dark => dark.as_ref().map(|(_, source)| source.clone()),
        ThemePreference::Light => light.as_ref().map(|(_, source)| source.clone()),
        _ => None,
    }
    .or(preference_source)
    .unwrap_or_default();
    let chosen = theme(ThemeOptions {
        theme: preference,
        theme_dark: dark.map(|(name, _)| ThemeName::new(name)),
        theme_light: light.map(|(name, _)| ThemeName::new(name)),
    });
    Some(BatTheme {
        name: chosen.to_string(),
        source,
    })
}

/// bat's user config file: `$BAT_CONFIG_PATH`, else `config` in
/// `$BAT_CONFIG_DIR`, else in `bat` under the XDG config directory.
fn config_file(var: &impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    if let Some(path) = var("BAT_CONFIG_PATH") {
        return Some(PathBuf::from(path));
    }
    let dir = match var("BAT_CONFIG_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => var("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute())
            .or_else(|| var("HOME").map(|home| Path::new(&home).join(".config")))?
            .join("bat"),
    };
    Some(dir.join("config"))
}

/// `line` split as a POSIX shell splits words: blanks separate them,
/// quotes group, and a backslash escapes the next character (inside double
/// quotes too).
fn shell_words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                in_word = true;
                word.extend(chars.by_ref().take_while(|&c| c != '\''));
            }
            '"' => {
                in_word = true;
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' => word.extend(chars.next()),
                        c => word.push(c),
                    }
                }
            }
            '\\' => {
                in_word = true;
                word.extend(chars.next());
            }
            c if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            c => {
                in_word = true;
                word.push(c);
            }
        }
    }
    if in_word {
        words.push(word);
    }
    words
}
