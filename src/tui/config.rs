//! `config.toml` in the configuration directory, read once at start-up:
//! the `[log]` table (the disk log, see [`super::disk_log`]) and the
//! `[windows]` table (the window minimum width), `[source]` wrapping, and
//! `[display]` frame pacing, `[editor]` provider policy and `[telemetry]` in-memory capacities. A missing file is no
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
#[derive(Debug, PartialEq)]
pub(super) struct Config {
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
    /// Problems found reading the file, for `*log*`.
    pub(super) problems: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            editor: super::external::editor::Settings::default(),
            log_dir: None,
            frame_rate: None,
            escape_time: None,
            windows_min_width: DEFAULT_MIN_WINDOW_COLUMNS,
            source_line_wrap_style: super::line_wrap::Style::default(),
            telemetry: Telemetry::default(),
            problems: Vec::new(),
        }
    }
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
            }
        }
    };
    let mut config = parse(&text, paths.state_dir.as_deref());
    let shown = crate::paths::display_home_path(&path);
    for problem in &mut config.problems {
        *problem = format!("{shown}: {problem}");
    }
    config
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
            ) {
                config.problems.push(format!("{key}: expected a table"));
            } else {
                config.problems.push(format!(
                    "{key}: unknown table (expected log, windows, source, display, telemetry, editor or input)"
                ));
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
            _ => config.problems.push(format!(
                "{key}: unknown table (expected log, windows, source, display, telemetry, editor or input)"
            )),
        }
    }
    if config.log_dir.is_none() && table.contains_key(LOG_TABLE) && state.is_none() {
        config
            .problems
            .push("log: no state directory (set XDG_STATE_HOME or HOME)".to_owned());
    }
    config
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
mod tests {
    use super::*;

    #[test]
    fn editor_provider_declarations_validate_independently_and_reject_detached_terminal() {
        use super::super::external::editor::{Completion, TerminalUse};
        let configured = parse("[editor]\nterminal='none'\ncompletion='await'", None);
        assert!(configured.problems.is_empty());
        assert_eq!(configured.editor.terminal, Some(TerminalUse::None));
        assert_eq!(configured.editor.completion, Some(Completion::Await));
        let invalid = parse("[editor]\nterminal='session'\ncompletion='detached'", None);
        assert_eq!(invalid.editor, Default::default());
        assert_eq!(invalid.problems.len(), 1);
        assert!(invalid.problems[0].contains("requires completion=await"));
        for text in [
            "[editor]\nterminal='unknown'",
            "[editor]\ncompletion=true",
            "[editor]\nwait=true",
        ] {
            assert!(!parse(text, None).problems.is_empty());
        }
    }

    #[test]
    fn telemetry_settings_accept_bounds_and_reject_each_invalid_value() {
        assert_eq!(parse("", None).telemetry, Telemetry::default());
        for (capture, queued, span, recent) in [(32, 1, 256, 64), (256, 1024, 262_144, 65_536)] {
            let config = parse(&format!("[telemetry]\ncapture-capacity={capture}\nqueued-batches={queued}\nspan-capacity={span}\nrecent-capacity={recent}"), None);
            assert!(config.problems.is_empty());
            assert_eq!(
                config.telemetry,
                Telemetry {
                    capture_capacity: capture,
                    queued_batches: queued,
                    span_capacity: span,
                    recent_capacity: recent
                }
            );
        }
        for (key, minimum, maximum) in [
            ("capture-capacity", 32, 256),
            ("queued-batches", 1, 1024),
            ("span-capacity", 256, 262_144),
            ("recent-capacity", 64, 65_536),
        ] {
            for value in [
                "-1".to_owned(),
                (minimum - 1).to_string(),
                (maximum + 1).to_string(),
                "true".to_owned(),
                "1.5".to_owned(),
                "'64'".to_owned(),
                "[]".to_owned(),
            ] {
                let config = parse(&format!("[telemetry]\n{key}={value}"), None);
                assert_eq!(config.telemetry, Telemetry::default());
                assert_eq!(config.problems.len(), 1);
            }
        }
        assert_eq!(parse("[telemetry]\nunknown=64", None).problems.len(), 1);
        assert_eq!(parse("telemetry=64", None).problems.len(), 1);
        let mixed = parse("[telemetry]\ncapture-capacity=1\nrecent-capacity=64", None);
        assert_eq!(
            mixed.telemetry.capture_capacity,
            Telemetry::default().capture_capacity
        );
        assert_eq!(mixed.telemetry.recent_capacity, 64);
        assert_eq!(mixed.problems.len(), 1);
    }

    #[test]
    fn display_frame_rate_accepts_none_auto_or_supported_integers() {
        use super::super::frame_rate::FpsPolicy;
        let config = parse("", None);
        assert_eq!(config.frame_rate, None);
        assert!(config.problems.is_empty());
        assert_eq!(
            parse("[display]\nframe-rate='auto'", None).frame_rate,
            Some(FpsPolicy::Auto)
        );
        for spelling in ["none", "no"] {
            assert_eq!(
                parse(&format!("[display]\nframe-rate='{spelling}'"), None).frame_rate,
                Some(FpsPolicy::Unrestricted)
            );
        }
        for rate in [30, 60, 120] {
            let config = parse(&format!("[display]\nframe-rate={rate}"), None);
            assert_eq!(config.frame_rate, FpsPolicy::from_fps(rate));
            assert!(config.problems.is_empty());
        }
        for value in [
            "0", "1", "5", "10", "15", "240", "241", "-1", "60.0", "true", "'60'", "'fast'", "[]",
        ] {
            let config = parse(&format!("[display]\nframe-rate={value}"), None);
            assert_eq!(config.frame_rate, None);
            assert_eq!(config.problems.len(), 1);
        }
        assert!(!parse("[display]\nunknown=60", None).problems.is_empty());
        assert!(!parse("display=60", None).problems.is_empty());
    }

    #[test]
    fn escape_time_config_and_startup_precedence_are_explicit() {
        assert_eq!(parse("", None).escape_time, None);
        for value in [0, 1, 10, 1000] {
            let config = parse(&format!("[input]\nescape-time={value}"), None);
            assert_eq!(config.escape_time, Some(value));
            assert!(config.problems.is_empty());
        }
        for value in ["-1", "1001", "true", "1.5", "'10'", "[]"] {
            let config = parse(&format!("[input]\nescape-time={value}"), None);
            assert_eq!(config.escape_time, None);
            assert_eq!(config.problems.len(), 1);
        }
        assert_eq!(parse("[input]\nother=10", None).problems.len(), 1);
        assert_eq!(parse("input=10", None).problems.len(), 1);
        assert_eq!(
            resolve_escape_time(None, Some(42), true),
            Duration::from_millis(42)
        );
        assert_eq!(resolve_escape_time(Some(0), Some(42), true), Duration::ZERO);
        assert_eq!(
            resolve_escape_time(None, None, true),
            Duration::from_millis(1)
        );
        assert_eq!(
            resolve_escape_time(None, None, false),
            Duration::from_millis(10)
        );
        assert_eq!(
            resolve_escape_time(Some(17), Some(42), true),
            Duration::from_millis(17)
        );
    }

    #[test]
    fn the_log_is_off_unless_config_turns_it_on() {
        let state = Path::new("/s/org-view");
        for text in ["", "[log]\n", "[log]\nenabled = false\n"] {
            assert_eq!(parse(text, Some(state)), Config::default(), "{text}");
        }
        let on = parse("[log]\nenabled = true\n", Some(state));
        assert_eq!(on.log_dir.as_deref(), Some(state));
        assert!(on.problems.is_empty());
        let bad = parse("[log]\nenabled = 1\nverbose = true\n[x]\n", Some(state));
        assert_eq!(bad.log_dir, None);
        assert_eq!(bad.problems.len(), 3, "{:?}", bad.problems);
        assert_eq!(parse("[log\n", None).problems.len(), 1);
    }

    #[test]
    fn the_window_minimum_defaults_and_reads_the_setting() {
        assert_eq!(parse("", None).windows_min_width, 10);
        let set = parse("[windows]\nmin-width = 24\n", None);
        assert_eq!(set.windows_min_width, 24);
        assert!(set.problems.is_empty());
        let floor = parse("[windows]\nmin-width = 4\n", None);
        assert_eq!(floor.windows_min_width, 4);
        assert!(floor.problems.is_empty());
    }

    #[test]
    fn a_bad_window_minimum_falls_back_with_one_warning() {
        for text in [
            "[windows]\nmin-width = 3\n",
            "[windows]\nmin-width = -5\n",
            "[windows]\nmin-width = \"wide\"\n",
            "[windows]\nmin-width = 12.5\n",
        ] {
            let config = parse(text, None);
            assert_eq!(config.windows_min_width, 10, "{text}");
            assert_eq!(config.problems.len(), 1, "{text}: {:?}", config.problems);
        }
        let unknown = parse("[windows]\nmax-width = 90\n", None);
        assert_eq!(unknown.windows_min_width, 10);
        assert_eq!(unknown.problems.len(), 1);
        assert_eq!(parse("windows = 3\n", None).problems.len(), 1);
    }

    #[test]
    fn source_wrapping_selects_one_module_and_rejects_overlapping_settings() {
        use super::super::line_wrap::Style;
        assert_eq!(parse("", None).source_line_wrap_style, Style::Indented);
        for style in [Style::Indented, Style::Character, Style::Off] {
            let settings = parse(
                &format!("[source]\nline-wrap-style = '{}'", style.name()),
                None,
            );
            assert_eq!(settings.source_line_wrap_style, style);
            assert!(settings.problems.is_empty());
        }
        for text in [
            "source = false",
            "[source]\nline-wrap-style = 1",
            "[source]\nline-wrap-style = 'word'",
            "[source]\nwrap = true",
            "[source]\nwrap-style = 'character'",
            "[source]\ncontinuation-indent = 2",
            "[source]\nmax-continuation-indent = 20",
        ] {
            let settings = parse(text, None);
            assert_eq!(settings.source_line_wrap_style, Style::Indented);
            assert_eq!(settings.problems.len(), 1, "{text}");
        }
    }

    #[test]
    fn both_tables_read_together() {
        let state = Path::new("/s/org-view");
        let both = parse(
            "[log]\nenabled = true\n[windows]\nmin-width = 30\n",
            Some(state),
        );
        assert_eq!(both.log_dir.as_deref(), Some(state));
        assert_eq!(both.windows_min_width, 30);
        assert!(both.problems.is_empty());
    }
}
