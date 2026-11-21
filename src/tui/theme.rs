//! The viewer's themes: the user's faces file, the theme stack and syntax
//! theme loading, over the face table in [`crate::faces`].
//!
//! The user's faces file (`faces.toml`, see [`load_user_faces`]) is read
//! once at start-up, before the first frame, and composed with the
//! application's catalog: its [`FaceLayout`] places each package's faces
//! after the core faces. A [`ThemeStack`] names the active themes (a base
//! and overlays); [`activate_stack`] makes one active, as the theme picker
//! does on every selection, and [`save_stack`] keeps the chosen one in a
//! state file beside the faces file ([`state_path`]) for the next start.
//!
//! Besides faces, a theme carries display settings ([`ThemeSettings`]),
//! each a key beside its faces (see [`SETTINGS`]): `syntax-theme`, one of
//! bat's themes, whose colours the renderer loads
//! ([`crate::syntax_assets::syntax_theme_colours`]), and `hide-emphasis-markers`.
//! Under every theme sits the syntax theme the user's own bat settings
//! choose ([`bat_theme`]), resolved once at start-up.

mod bat_theme;

pub(super) use bat_theme::VARIABLES as BAT_VARIABLES;

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};

use crate::faces::{
    self, ATTRIBUTES, DEFAULT_SYNTAX_THEME, FaceAttributes, FaceLayout, SyntaxTheme, Theme,
    ThemeSettings,
};
use crate::syntax_assets::syntax_theme_colours;

/// Reads one setting's value into a theme's settings, or says why not.
type SettingParser =
    fn(&toml::Value, &mut SettingsLoader, &mut ThemeSettings) -> Result<(), String>;

/// Every theme setting: its key beside the faces, and its parser.
const SETTINGS: &[(&str, SettingParser)] = &[
    ("syntax-theme", parse_syntax_theme),
    ("hide-emphasis-markers", parse_hide_emphasis_markers),
];

fn parse_hide_emphasis_markers(
    value: &toml::Value,
    _: &mut SettingsLoader,
    settings: &mut ThemeSettings,
) -> Result<(), String> {
    settings.hide_emphasis_markers = Some(value.as_bool().ok_or("expected true or false")?);
    Ok(())
}

fn parse_syntax_theme(
    value: &toml::Value,
    loader: &mut SettingsLoader,
    settings: &mut ThemeSettings,
) -> Result<(), String> {
    let name = value
        .as_str()
        .ok_or("expected a bat theme name such as \"Nord\"")?;
    settings.syntax_theme = Some(loader.syntax_theme(name)?);
    Ok(())
}

/// bat's themes drawn from the terminal's palette: bat marks their colours
/// with alpha 0 (and the default colour with 1), and the viewer draws exact
/// colours only. Known by name, so reading a faces file loads no theme
/// (`bats_palette_themes_are_the_ones_named` keeps the list true).
const PALETTE_THEMES: &[&str] = &["ansi", "base16", "base16-256"];

/// What theme settings load while one faces file is read. bat's theme set
/// loads for the list of its names on the first syntax theme the process
/// has not seen, and only then: a faces file that names none costs
/// nothing.
#[derive(Default)]
struct SettingsLoader {
    bat: Option<bat::assets::HighlightingAssets>,
}

impl SettingsLoader {
    /// bat's theme `name`, or why not.
    fn syntax_theme(&mut self, name: &str) -> Result<SyntaxTheme, String> {
        if let Some(theme) = SyntaxTheme::known(name) {
            return Ok(theme);
        }
        let bat = self
            .bat
            .get_or_insert_with(bat::assets::HighlightingAssets::from_binary);
        if !bat.themes().any(|known| known == name) {
            return Err(format!(
                "no bat syntax theme named {name:?} (bat has {})",
                bat.themes().collect::<Vec<_>>().join(", ")
            ));
        }
        if PALETTE_THEMES.contains(&name) {
            return Err(format!(
                "{name:?} uses the terminal's palette, which the viewer does not draw; \
                 choose a theme with exact colours"
            ));
        }
        Ok(SyntaxTheme::named(name))
    }
}

/// Makes the default theme with `auto-dim-other-buffers` set to `bg` active
/// on this test thread, which turns inactive-window dimming on.
#[cfg(test)]
pub(crate) fn activate_auto_dim(bg: &str) -> u64 {
    let text = format!("[themes.dim]\nauto-dim-other-buffers = {{ bg = \"{bg}\" }}\n");
    let (file, problems) = parse_faces_file(&text);
    assert!(problems.is_empty(), "{problems:?}");
    faces::activate(&[&file.themes["dim"]])
}

/// A faces file: named sparse themes, the stack of them active at
/// start-up, and the user's own faces, always on top.
#[derive(Debug, Default)]
pub(crate) struct FacesFile {
    /// By name.
    pub themes: std::collections::BTreeMap<String, Theme>,
    pub active: Vec<String>,
    pub faces: Theme,
}

/// The active themes by name: a base theme (`None` is the built-in
/// default) and overlays above it, lowest first. `M-x load-theme` replaces
/// the base and keeps the overlays; `enable-theme` and `disable-theme` add
/// and remove overlays. The faces file's own `[faces]` always sit on top.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct ThemeStack {
    pub base: Option<String>,
    pub overlays: Vec<String>,
}

impl ThemeStack {
    /// This stack on another base; an overlay of the same theme leaves.
    pub(crate) fn with_base(&self, base: Option<&str>) -> Self {
        Self {
            base: base.map(str::to_owned),
            overlays: self
                .overlays
                .iter()
                .filter(|overlay| Some(overlay.as_str()) != base)
                .cloned()
                .collect(),
        }
    }

    /// This stack with `name` on top of its overlays.
    pub(crate) fn enabled(&self, name: &str) -> Self {
        let mut stack = self.disabled(name);
        stack.overlays.push(name.to_owned());
        stack
    }

    /// This stack without the overlay `name`.
    pub(crate) fn disabled(&self, name: &str) -> Self {
        Self {
            base: self.base.clone(),
            overlays: self
                .overlays
                .iter()
                .filter(|overlay| *overlay != name)
                .cloned()
                .collect(),
        }
    }

    /// Whether `name` is the base or one of the overlays.
    pub(crate) fn contains(&self, name: &str) -> bool {
        self.base.as_deref() == Some(name) || self.overlays.iter().any(|overlay| overlay == name)
    }

    /// The layers to composite: the base, the overlays in order, then the
    /// file's own faces. Names the file does not define are skipped.
    fn layers<'a>(&self, file: &'a FacesFile) -> Vec<&'a Theme> {
        self.base
            .iter()
            .chain(&self.overlays)
            .filter_map(|name| file.themes.get(name))
            .chain(std::iter::once(&file.faces))
            .collect()
    }

    /// The stack as the state file stores it.
    fn to_toml(&self) -> String {
        let mut table = toml::Table::new();
        if let Some(base) = &self.base {
            table.insert("base".to_owned(), toml::Value::String(base.clone()));
        }
        table.insert(
            "overlays".to_owned(),
            toml::Value::Array(
                self.overlays
                    .iter()
                    .map(|name| toml::Value::String(name.clone()))
                    .collect(),
            ),
        );
        format!("{STATE_HEADER}{table}")
    }
}

/// The comment at the top of the state file.
const STATE_HEADER: &str = "\
# The themes peregrine last chose with M-x load-theme, enable-theme and
# disable-theme. It replaces `active` in the faces file beside it; delete
# this file to start from `active` again. peregrine rewrites it.
";

/// Parses a state file against the faces file's themes. A name the faces
/// file no longer defines is dropped and reported.
pub(crate) fn parse_state(text: &str, file: &FacesFile) -> (ThemeStack, Vec<String>) {
    let mut stack = ThemeStack::default();
    let mut problems = Vec::new();
    let table = match text.parse::<toml::Table>() {
        Ok(table) => table,
        Err(error) => {
            problems.push(format!("not valid TOML: {}", error.message()));
            return (stack, problems);
        }
    };
    let known = |name: &toml::Value, field: &str, problems: &mut Vec<String>| match name.as_str() {
        Some(name) if file.themes.contains_key(name) => Some(name.to_owned()),
        Some(name) => {
            problems.push(format!("{field}: no theme named {name}"));
            None
        }
        None => {
            problems.push(format!("{field}: {name} is not a theme name"));
            None
        }
    };
    for (key, value) in &table {
        match (key.as_str(), value) {
            ("base", name) => stack.base = known(name, "base", &mut problems),
            ("overlays", toml::Value::Array(names)) => {
                for name in names {
                    if let Some(name) = known(name, "overlays", &mut problems) {
                        stack = stack.enabled(&name);
                    }
                }
            }
            _ => problems.push(format!("{key}: unknown key (expected base or overlays)")),
        }
    }
    (stack.with_base(stack.base.clone().as_deref()), problems)
}

/// Where the chosen stack persists: beside the faces file, named after it
/// (`faces.toml` keeps `faces.state.toml`). A separate file, so the
/// user's faces file (its comments and layout, or a read-only link to it)
/// is never rewritten, and theme names stay with the file defining them.
pub(crate) fn state_path(faces: &Path) -> PathBuf {
    let stem = faces
        .file_stem()
        .map_or_else(|| "faces".into(), |stem| stem.to_string_lossy());
    faces.with_file_name(format!("{stem}.state.toml"))
}

/// Writes `stack` to the state file at `path`, through a temporary file
/// renamed into place.
pub(crate) fn write_state(path: &Path, stack: &ThemeStack) -> std::io::Result<()> {
    pere_text::fs::write_atomic(path, stack.to_toml().as_bytes())
}

#[cfg(not(test))]
static STACK: Mutex<ThemeStack> = Mutex::new(ThemeStack {
    base: None,
    overlays: Vec::new(),
});

#[cfg(test)]
thread_local! {
    /// Each test thread's own stack, as with `TEST_THEME`.
    static TEST_STACK: std::cell::RefCell<ThemeStack> =
        const { std::cell::RefCell::new(ThemeStack { base: None, overlays: Vec::new() }) };
}

/// The active stack.
pub(crate) fn stack() -> ThemeStack {
    #[cfg(not(test))]
    return STACK.lock().unwrap_or_else(PoisonError::into_inner).clone();
    #[cfg(test)]
    TEST_STACK.with(|stack| stack.borrow().clone())
}

/// Makes `stack` over `file` the active theme and returns its generation.
/// A stack activated before reuses its table: no work beyond the lookup.
pub(crate) fn activate_stack(file: &FacesFile, stack: &ThemeStack) -> u64 {
    activate_stack_in(faces::current().layout(), file, stack)
}

/// [`activate_stack`] in `layout`.
fn activate_stack_in(layout: &FaceLayout, file: &FacesFile, stack: &ThemeStack) -> u64 {
    #[cfg(not(test))]
    {
        *STACK.lock().unwrap_or_else(PoisonError::into_inner) = stack.clone();
    }
    #[cfg(test)]
    TEST_STACK.with(|current| *current.borrow_mut() = stack.clone());
    activate_in(layout, &stack.layers(file))
}

/// Makes the default theme of `layout` with `overlays` active and returns
/// its generation: for every thread, or under test for this test's thread.
/// Off the frame path: a user action or start-up.
fn activate_in(layout: &FaceLayout, overlays: &[&Theme]) -> u64 {
    let bat = BAT_LAYER.get();
    let layers: Vec<&Theme> = bat.into_iter().chain(overlays.iter().copied()).collect();
    let table = faces::resolve(layout, &layers);
    // A theme the user selects loads now, off the frame path, not in a
    // highlighter. bat's theme, like the built-in default, loads on a
    // worker (`prefetch_theme`), keeping it off start-up.
    let from_bat = bat.and_then(|layer| layer.settings.syntax_theme);
    if let Some(syntax_theme) = table.settings().syntax_theme
        && Some(syntax_theme) != from_bat
    {
        syntax_theme_colours(syntax_theme);
    }
    #[cfg(not(test))]
    faces::install(table);
    #[cfg(test)]
    faces::install_on_this_thread(table);
    table.generation()
}

/// Keeps `stack` for the next start, in the state file beside the faces
/// file. Returns where, or why not.
pub(crate) fn save_stack(stack: &ThemeStack) -> Result<PathBuf, String> {
    let path = LOADED_FROM
        .get()
        .map(|faces| state_path(faces))
        .ok_or("no faces file to keep the themes beside")?;
    write_state(&path, stack).map_err(|error| {
        format!(
            "could not write {}: {error}",
            crate::paths::display_home_path(&path)
        )
    })?;
    Ok(path)
}

/// Parses a faces file against the active theme's layout (see
/// [`parse_faces_file_in`]).
#[cfg(test)]
pub(crate) fn parse_faces_file(text: &str) -> (FacesFile, Vec<String>) {
    parse_faces_file_in(text, faces::current().layout())
}

/// Parses a faces file, naming faces as `layout` places them. Each problem
/// is one line naming the face and field; the rest of the file still
/// applies.
fn parse_faces_file_in(text: &str, layout: &FaceLayout) -> (FacesFile, Vec<String>) {
    let mut file = FacesFile::default();
    let mut problems = Vec::new();
    let table = match text.parse::<toml::Table>() {
        Ok(table) => table,
        Err(error) => {
            problems.push(format!("not valid TOML: {}", error.message()));
            return (file, problems);
        }
    };
    let mut loader = SettingsLoader::default();
    for (key, value) in &table {
        match (key.as_str(), value) {
            ("active", toml::Value::Array(names)) => {
                for name in names {
                    match name.as_str() {
                        Some(name) => file.active.push(name.to_owned()),
                        None => problems.push(format!("active: {name} is not a theme name")),
                    }
                }
            }
            ("faces", toml::Value::Table(faces)) => {
                file.faces = parse_theme("faces", faces, layout, &mut loader, &mut problems);
            }
            ("themes", toml::Value::Table(themes)) => {
                for (name, theme) in themes {
                    match theme {
                        toml::Value::Table(faces) => {
                            let theme =
                                parse_theme(name, faces, layout, &mut loader, &mut problems);
                            file.themes.insert(name.clone(), theme);
                        }
                        _ => problems.push(format!("themes.{name}: not a table of faces")),
                    }
                }
            }
            _ => problems.push(format!(
                "{key}: unknown key (expected active, [faces] or [themes.NAME])"
            )),
        }
    }
    file.active.retain(|name| {
        let known = file.themes.contains_key(name);
        if !known {
            problems.push(format!("active: no theme named {name}"));
        }
        known
    });
    (file, problems)
}

fn parse_theme(
    name: &str,
    faces: &toml::Table,
    layout: &FaceLayout,
    loader: &mut SettingsLoader,
    problems: &mut Vec<String>,
) -> Theme {
    let mut theme = Theme {
        name: name.to_owned(),
        ..Theme::default()
    };
    for (face_name, value) in faces {
        if let Some((_, parse)) = SETTINGS.iter().find(|(key, _)| key == face_name) {
            if let Err(problem) = parse(value, loader, &mut theme.settings) {
                problems.push(format!("{name}: {face_name}: {problem}"));
            }
            continue;
        }
        let Some(face) = layout.named(face_name) else {
            problems.push(format!("{name}: unknown face {face_name}"));
            continue;
        };
        let toml::Value::Table(fields) = value else {
            problems.push(format!(
                "{name}: {face_name}: expected a table such as {{ fg = \"#51afef\", bold = true }}"
            ));
            continue;
        };
        let mut attributes = FaceAttributes::default();
        for (field, value) in fields {
            let at = || format!("{name}: {face_name}.{field}");
            match field.as_str() {
                "fg" | "bg" => match value.as_str().map(parse_colour) {
                    Some(Some(colour)) => {
                        if field == "fg" {
                            attributes.fg = Some(colour);
                        } else {
                            attributes.bg = Some(colour);
                        }
                    }
                    _ => problems.push(format!(
                        "{}: bad colour {value} (use \"#rrggbb\", \"#rgb\" or \"default\")",
                        at()
                    )),
                },
                _ => match ATTRIBUTES
                    .iter()
                    .find(|(attribute, _, _)| attribute == field)
                {
                    Some((_, bit, _)) => match value.as_bool() {
                        Some(on) => {
                            attributes.attrs_mask |= bit;
                            if on {
                                attributes.attrs |= bit;
                            }
                        }
                        None => problems.push(format!("{}: expected true or false", at())),
                    },
                    None => problems.push(format!(
                        "{}: unknown attribute (expected fg, bg, {})",
                        at(),
                        ATTRIBUTES
                            .iter()
                            .map(|(attribute, _, _)| *attribute)
                            .collect::<Vec<_>>()
                            .join(", ")
                    )),
                },
            }
        }
        theme.faces.push((face, attributes));
    }
    theme
}

/// `"#rrggbb"`, `"#rgb"`, or `"default"` for the terminal's own colour.
fn parse_colour(text: &str) -> Option<Option<[u8; 3]>> {
    if text == "default" {
        return Some(None);
    }
    let hex = text.strip_prefix('#')?;
    if !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let channel = |index: usize, len: usize| {
        let value = u8::from_str_radix(&hex[index * len..(index + 1) * len], 16).ok()?;
        Some(if len == 1 { value * 17 } else { value })
    };
    let len = match hex.len() {
        6 => 2,
        3 => 1,
        _ => return None,
    };
    Some(Some([channel(0, len)?, channel(1, len)?, channel(2, len)?]))
}

/// Where the faces file is: `$PERE_FACES`, else `faces.toml` in
/// `$XDG_CONFIG_HOME/peregrine` or `~/.config/peregrine`.
pub(crate) fn faces_file_path() -> Option<(PathBuf, bool)> {
    super::bootstrap::startup_paths().faces_file.clone()
}

/// The faces file read at start-up, for choosing themes later.
static LOADED: OnceLock<FacesFile> = OnceLock::new();
/// Where it was read from, which places the state file.
static LOADED_FROM: OnceLock<PathBuf> = OnceLock::new();
/// The bottom layer: the syntax theme the user's bat settings choose, set
/// once at start-up by [`load_bat_layer`].
static BAT_LAYER: OnceLock<Theme> = OnceLock::new();

/// Reads the user's bat settings once and keeps their syntax theme as the
/// bottom layer. A name bat does not know is a problem, and the built-in
/// default stays.
fn load_bat_layer() {
    let variables = &super::bootstrap::startup_paths().bat_variables;
    let Some(chosen) = bat_theme::user_bat_theme(
        |name| {
            variables
                .iter()
                .find(|(variable, _)| *variable == name)
                .map(|(_, value)| value.clone())
        },
        |path| std::fs::read_to_string(path).ok(),
    ) else {
        return;
    };
    match bat_layer(&chosen.name) {
        Ok(layer) => {
            let _ = BAT_LAYER.set(layer);
        }
        Err(problem) => report_from(&chosen.source, vec![problem]),
    }
}

/// The layer that sets only bat's syntax theme `name`, or why not.
fn bat_layer(name: &str) -> Result<Theme, String> {
    let syntax_theme = SettingsLoader::default()
        .syntax_theme(name)
        .map_err(|problem| format!("{problem}; using {DEFAULT_SYNTAX_THEME}"))?;
    Ok(Theme {
        name: "bat".to_owned(),
        faces: Vec::new(),
        settings: ThemeSettings {
            syntax_theme: Some(syntax_theme),
            ..ThemeSettings::default()
        },
    })
}

/// Problems found while loading, until the viewer shows them.
static PROBLEMS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Composes the faces with `catalog`'s package faces ([`FaceLayout`]),
/// reads the user's faces file against that layout if there is one, and
/// activates its start-up stack, else the default theme. Runs once, before
/// the first frame; problems wait for [`take_problems`]. A missing file at
/// the default place is no problem; a missing `$PERE_FACES` file is.
pub(crate) fn load_user_faces(catalog: &pere_core::mode::Catalog) {
    load_bat_layer();
    let layout = FaceLayout::of(catalog.package_faces());
    let Some((path, explicit)) = faces_file_path() else {
        activate_in(&layout, &[]);
        return;
    };
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) => {
            if explicit || error.kind() != std::io::ErrorKind::NotFound {
                report(&path, vec![format!("could not read: {error}")]);
            }
            activate_in(&layout, &[]);
            return;
        }
    };
    let (file, problems) = parse_faces_file_in(&text, &layout);
    report(&path, problems);
    let file = LOADED.get_or_init(|| file);
    let _ = LOADED_FROM.set(path.clone());
    // The stack chosen last time, else the file's `active` over the
    // built-in default.
    let state = state_path(&path);
    let stack = match std::fs::read_to_string(&state) {
        Ok(text) => {
            let (stack, problems) = parse_state(&text, file);
            report(&state, problems);
            stack
        }
        Err(error) => {
            if error.kind() != std::io::ErrorKind::NotFound {
                report(&state, vec![format!("could not read: {error}")]);
            }
            ThemeStack {
                base: None,
                overlays: file.active.clone(),
            }
        }
    };
    activate_stack_in(&layout, file, &stack);
}

fn report(path: &Path, problems: Vec<String>) {
    report_from(&crate::paths::display_home_path(path), problems);
}

/// Keeps `problems` found in `shown`, a file or a setting's name.
fn report_from(shown: &str, problems: Vec<String>) {
    PROBLEMS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .extend(
            problems
                .into_iter()
                .map(|problem| format!("{shown}: {problem}")),
        );
}

/// The faces file read at start-up, or an empty one: the themes the theme
/// picker offers besides the built-in default.
pub(crate) fn faces_file() -> &'static FacesFile {
    static EMPTY: FacesFile = FacesFile {
        themes: std::collections::BTreeMap::new(),
        active: Vec::new(),
        faces: Theme {
            name: String::new(),
            faces: Vec::new(),
            settings: ThemeSettings {
                syntax_theme: None,
                hide_emphasis_markers: None,
            },
        },
    };
    LOADED.get().unwrap_or(&EMPTY)
}

/// Takes the faces file's problems, each once.
pub(crate) fn take_problems() -> Vec<String> {
    std::mem::take(&mut *PROBLEMS.lock().unwrap_or_else(PoisonError::into_inner))
}

#[cfg(test)]
mod tests;
