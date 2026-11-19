//! `config.toml` in the configuration directory, read once at start-up:
//! the `[log]` table (the disk log, see [`super::disk_log`]) and the
//! `[windows]` table (the window minimum width), `[source]` wrapping, and
//! `[display]` frame pacing, `[editor]` provider policy, `[telemetry]` in-memory
//! capacities, `[fill]` the default fill column and `[extensions]` directory paths. A missing file is no
//! problem and leaves every default; each problem found is reported once in
//! `*log*` and its setting keeps the default.

use super::window::{DEFAULT_MIN_WINDOW_COLUMNS, MIN_WINDOW_COLUMNS_FLOOR};
use std::path::{Path, PathBuf};
use std::time::Duration;

const DEFAULT_ESCAPE_TIME_MS: u64 = 10;
const TMUX_ESCAPE_TIME_MS: u64 = 1;
const MAX_ESCAPE_TIME_MS: u64 = 1000;

pub(super) fn resolve_escape_time(cli: Option<u64>, saved: Option<u64>, tmux: bool) -> Duration {
    Duration::from_millis(cli.or(saved).unwrap_or(if tmux {
        TMUX_ESCAPE_TIME_MS
    } else {
        DEFAULT_ESCAPE_TIME_MS
    }))
}

const LOG_TABLE: &str = "log";
const WINDOWS_TABLE: &str = "windows";
const DISPLAY_TABLE: &str = "display";
const SOURCE_TABLE: &str = "source";
const TELEMETRY_TABLE: &str = "telemetry";
const EDITOR_TABLE: &str = "editor";
const INPUT_TABLE: &str = "input";
const EXTENSIONS_TABLE: &str = "extensions";
const FILL_TABLE: &str = "fill";
const UNKNOWN_TABLE: &str = "unknown table (expected log, windows, source, display, telemetry, editor, input, fill or extensions)";

/// Validated startup bounds for fixed capture and background-owned retention.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Telemetry {
    pub(super) capture_capacity: usize,
    pub(super) queued_batches: usize,
    pub(super) span_capacity: usize,
    pub(super) recent_capacity: usize,
}
impl Telemetry {
    pub(super) const DEFAULT: Self = Self {
        capture_capacity: crate::event_trace::DEFAULT_CAPTURE_CAPACITY,
        queued_batches: crate::event_trace::DEFAULT_QUEUED_BATCHES,
        span_capacity: 8192,
        recent_capacity: 4096,
    };
}
impl Default for Telemetry {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// What `config.toml` says.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Config {
    /// Retained without filesystem probes; relative to the configuration directory.
    pub(super) extension_directories: Vec<PathBuf>,
    pub(super) editor: super::external::editor::Settings,
    /// The frame-wide startup publication rate.
    pub(super) frame_rate: Option<super::frame_rate::FpsPolicy>,
    /// Optional explicit lone-Esc wait, in milliseconds.
    pub(super) escape_time: Option<u64>,
    /// The directory the disk log writes to, when the log is on.
    pub(super) log_dir: Option<PathBuf>,
    /// A content window's minimum width in columns (`windows.min-width`).
    pub(super) windows_min_width: usize,
    /// The default inherited by source buffers without a local override.
    pub(super) source_line_wrap_style: super::line_wrap::Style,
    /// In-memory trace capture and retention limits, resolved once.
    pub(super) telemetry: Telemetry,
    /// `fill.column`: the fill column of every filled buffer, below
    /// `--fill-column`; the command line applies it before any render.
    pub(crate) fill_column: Option<usize>,
    /// Problems found reading the file, for `*log*`.
    pub(super) problems: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            extension_directories: Vec::new(),
            editor: super::external::editor::Settings::default(),
            log_dir: None,
            frame_rate: None,
            escape_time: None,
            windows_min_width: DEFAULT_MIN_WINDOW_COLUMNS,
            source_line_wrap_style: super::line_wrap::Style::default(),
            telemetry: Telemetry::default(),
            fill_column: None,
            problems: Vec::new(),
        }
    }
}

/// `config.toml`, read once per process: the command line takes the fill
/// defaults from it before the first render, and the viewer's start-up
/// takes the rest and reports its problems.
pub(crate) fn startup() -> &'static Config {
    static STARTUP: std::sync::OnceLock<Config> = std::sync::OnceLock::new();
    STARTUP.get_or_init(|| load(super::bootstrap::startup_paths()))
}

/// Reads `config.toml` beside the faces file.
pub(super) fn load(paths: &super::bootstrap::StartupPaths) -> Config {
    let Some(path) = paths.config_dir.as_ref().map(|dir| dir.join("config.toml")) else {
        return Config::default();
    };
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Config::default(),
        Err(error) => {
            return Config {
                problems: vec![format!(
                    "{}: could not read: {error}",
                    crate::paths::display_home_path(&path)
                )],
                ..Config::default()
            };
        }
    };
    let mut config = parse(&text, paths.state_dir.as_deref());
    config.resolve_extensions(path.parent().expect("configuration file has parent"));
    let shown = crate::paths::display_home_path(&path);
    for problem in &mut config.problems {
        *problem = format!("{shown}: {problem}");
    }
    config
}

impl Config {
    fn resolve_extensions(&mut self, config_dir: &Path) {
        for directory in &mut self.extension_directories {
            *directory = config_dir.join(&*directory);
        }
    }

    /// The first outline request or extension-command discovery inspects the
    /// retained list. Live callers and registry installation land separately.
    #[cfg(feature = "ext")]
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "C1112/C1113 supply the first live triggers")
    )]
    pub(super) fn extension_trigger(
        &self,
        catalog: std::sync::Arc<pere_core::mode::Catalog>,
        activity: std::sync::Arc<crate::ext::host::Activity>,
    ) -> crate::worker::WorkerJob<Vec<Result<crate::ext::manifest::Verified, String>>> {
        crate::ext::manifest::on_trigger(self.extension_directories.clone(), catalog, activity)
    }
}

/// The settings in the text of `config.toml`.
fn parse(text: &str, state: Option<&Path>) -> Config {
    let mut config = Config::default();
    let table: toml::Table = match text.parse() {
        Ok(table) => table,
        Err(error) => {
            config.problems.push(format!("invalid TOML: {error}"));
            return config;
        }
    };
    for (key, value) in &table {
        let Some(section) = value.as_table() else {
            if matches!(
                key.as_str(),
                LOG_TABLE
                    | WINDOWS_TABLE
                    | SOURCE_TABLE
                    | DISPLAY_TABLE
                    | TELEMETRY_TABLE
                    | EDITOR_TABLE
                    | INPUT_TABLE
                    | FILL_TABLE
                    | EXTENSIONS_TABLE
            ) {
                config.problems.push(format!("{key}: expected a table"));
            } else {
                config.problems.push(format!("{key}: {UNKNOWN_TABLE}"));
            }
            continue;
        };
        match key.as_str() {
            LOG_TABLE => parse_log(section, state, &mut config),
            WINDOWS_TABLE => parse_windows(section, &mut config),
            DISPLAY_TABLE => parse_display(section, &mut config),
            SOURCE_TABLE => parse_source(section, &mut config),
            TELEMETRY_TABLE => parse_telemetry(section, &mut config),
            EDITOR_TABLE => parse_editor(section, &mut config),
            INPUT_TABLE => parse_input(section, &mut config),
            EXTENSIONS_TABLE => parse_extensions(section, &mut config),
            FILL_TABLE => parse_fill(section, &mut config),
            _ => config.problems.push(format!("{key}: {UNKNOWN_TABLE}")),
        }
    }
    if config.log_dir.is_none() && table.contains_key(LOG_TABLE) && state.is_none() {
        config
            .problems
            .push("log: no state directory (set XDG_STATE_HOME or HOME)".to_owned());
    }
    config
}

fn parse_extensions(table: &toml::Table, config: &mut Config) {
    for (key, value) in table {
        if key != "directories" {
            config.problems.push(format!(
                "extensions.{key}: unknown key (expected directories)"
            ));
            continue;
        }
        let directories = value.as_array().and_then(|items| {
            items
                .iter()
                .map(|item| item.as_str().filter(|s| !s.is_empty()).map(PathBuf::from))
                .collect::<Option<Vec<_>>>()
        });
        match directories {
            Some(directories) => config.extension_directories = directories,
            None => config
                .problems
                .push("extensions.directories: expected a list of nonempty paths".into()),
        }
    }
}

fn parse_editor(table: &toml::Table, config: &mut Config) {
    use super::external::editor::{Completion, TerminalUse};
    for (key, value) in table {
        if key == "describe" {
            match value.as_bool() {
                Some(value) => config.editor.describe = value,
                None => config
                    .problems
                    .push("editor.describe: expected true or false".into()),
            }
            continue;
        }
        match (key.as_str(), value.as_str()) {
            ("terminal", Some("none")) => config.editor.terminal = Some(TerminalUse::None),
            ("terminal", Some("session")) => config.editor.terminal = Some(TerminalUse::Session),
            ("completion", Some("detached")) => {
                config.editor.completion = Some(Completion::Detached)
            }
            ("completion", Some("await")) => config.editor.completion = Some(Completion::Await),
            ("terminal", _) => config
                .problems
                .push("editor.terminal: expected none or session".into()),
            ("completion", _) => config
                .problems
                .push("editor.completion: expected detached or await".into()),
            _ => config.problems.push(format!(
                "editor.{key}: unknown key (expected terminal, completion or describe)"
            )),
        }
    }
    if config.editor.terminal == Some(TerminalUse::Session)
        && config.editor.completion == Some(Completion::Detached)
    {
        config
            .problems
            .push("editor: terminal=session requires completion=await".into());
        config.editor = super::external::editor::Settings::default();
    }
}

/// `[fill] column = 100`, within `render::FILL_COLUMN_RANGE`.
fn parse_fill(fill: &toml::Table, config: &mut Config) {
    let range = crate::render::FILL_COLUMN_RANGE;
    for (key, value) in fill {
        if key != "column" {
            config
                .problems
                .push(format!("fill.{key}: unknown key (expected column)"));
            continue;
        }
        match value
            .as_integer()
            .and_then(|value| usize::try_from(value).ok())
            .filter(|value| range.contains(value))
        {
            Some(value) => config.fill_column = Some(value),
            None => config.problems.push(format!(
                "fill.{key}: expected a whole number from {} to {}",
                range.start(),
                range.end()
            )),
        }
    }
}

/// `[log] enabled = true`.
fn parse_log(log: &toml::Table, state: Option<&Path>, config: &mut Config) {
    for (key, value) in log {
        match (key.as_str(), value.as_bool()) {
            ("enabled", Some(true)) => config.log_dir = state.map(Path::to_path_buf),
            ("enabled", Some(false)) => {}
            ("enabled", None) => config
                .problems
                .push("log.enabled: expected true or false".to_owned()),
            _ => config
                .problems
                .push(format!("log.{key}: unknown key (expected enabled)")),
        }
    }
}

/// `[windows] min-width = 10`.
fn parse_windows(windows: &toml::Table, config: &mut Config) {
    for (key, value) in windows {
        if key != "min-width" {
            config.problems.push(format!(
                "windows.{key}: unknown key (expected windows.min-width)"
            ));
            continue;
        }
        match value.as_integer().map(usize::try_from) {
            Some(Ok(width)) if width >= MIN_WINDOW_COLUMNS_FLOOR => {
                config.windows_min_width = width;
            }
            _ => config.problems.push(format!(
                "windows.min-width: expected a whole number of at least \
                 {MIN_WINDOW_COLUMNS_FLOOR}; using {DEFAULT_MIN_WINDOW_COLUMNS}"
            )),
        }
    }
}

/// An explicit frame-local startup rate; invalid values retain the width default.
fn parse_display(display: &toml::Table, config: &mut Config) {
    for (key, value) in display {
        if key != "frame-rate" {
            config
                .problems
                .push(format!("display.{key}: unknown key (expected frame-rate)"));
            continue;
        }
        if let Some(rate) = value
            .as_integer()
            .and_then(super::frame_rate::FpsPolicy::from_fps)
            .or_else(|| {
                value
                    .as_str()
                    .filter(|text| matches!(*text, "none" | "no" | "auto"))
                    .and_then(|text| text.parse().ok())
            })
        {
            config.frame_rate = Some(rate);
        } else {
            config
                .problems
                .push("display.frame-rate: expected none, auto, 30, 60 or 120".to_owned());
        }
    }
}

/// `[input] escape-time` sets the checked lone-Esc wait in milliseconds.
fn parse_input(input: &toml::Table, config: &mut Config) {
    for (key, value) in input {
        if key != "escape-time" {
            config
                .problems
                .push(format!("input.{key}: unknown key (expected escape-time)"));
            continue;
        }
        match value
            .as_integer()
            .and_then(|value| u64::try_from(value).ok())
        {
            Some(value @ 0..=MAX_ESCAPE_TIME_MS) => config.escape_time = Some(value),
            _ => config.problems.push(
                "input.escape-time: expected a whole number from 0 to 1000 milliseconds".to_owned(),
            ),
        }
    }
}

/// `[source] line-wrap-style = "indented"` selects one wrapping module.
fn parse_source(source: &toml::Table, config: &mut Config) {
    use super::line_wrap::Style;
    for (key, value) in source {
        if key != "line-wrap-style" {
            config.problems.push(format!(
                "source.{key}: unknown key (expected line-wrap-style)"
            ));
            continue;
        }
        match value.as_str() {
            Some("indented") => config.source_line_wrap_style = Style::Indented,
            Some("character") => config.source_line_wrap_style = Style::Character,
            Some("off") => config.source_line_wrap_style = Style::Off,
            _ => config
                .problems
                .push("source.line-wrap-style: expected indented, character or off".to_owned()),
        }
    }
}

/// Invalid bounds retain only that setting's startup default.
fn parse_telemetry(table: &toml::Table, config: &mut Config) {
    for (key, value) in table {
        let (setting, minimum, maximum) = match key.as_str() {
            "capture-capacity" => (
                &mut config.telemetry.capture_capacity,
                crate::event_trace::MIN_CAPTURE_CAPACITY,
                crate::event_trace::RECORDS_PER_BATCH,
            ),
            "queued-batches" => (
                &mut config.telemetry.queued_batches,
                1,
                crate::event_trace::MAX_QUEUED_BATCHES,
            ),
            "span-capacity" => (&mut config.telemetry.span_capacity, 256, 262_144),
            "recent-capacity" => (&mut config.telemetry.recent_capacity, 64, 65_536),
            _ => {
                config.problems.push(format!("telemetry.{key}: unknown key (expected capture-capacity, queued-batches, span-capacity or recent-capacity)"));
                continue;
            }
        };
        match value
            .as_integer()
            .and_then(|value| usize::try_from(value).ok())
            .filter(|value| (minimum..=maximum).contains(value))
        {
            Some(value) => *setting = value,
            None => config.problems.push(format!(
                "telemetry.{key}: expected a whole number from {minimum} to {maximum}"
            )),
        }
    }
}

#[cfg(test)]
mod tests;
