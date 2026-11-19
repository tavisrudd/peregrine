//! Launch adapters, cold session construction and checked terminal teardown.
//! Runtime owners transfer straight to the event loop; this module retains no
//! live navigation or frame state.
use super::{
    App, Canvas, FileLink, FrameTimer, InitialTarget, JumpTarget, Keymap, LinkPulse, MessageLog,
    Navigation, Overlay, PageRamp, PositionNotice, ResolvedSource, ScreenSize, SourceView,
    UiOutput, ViewCommand, WheelRamp, WorkerJob, announce_duplicate_id, announce_face_problems,
    async_open, buffer, config, disk_log, display_home_path, document_title, entry_view, external,
    fatal_signal, file_monitor, frame_state, frontend, initial_source_mark, key_input,
    large_file_section, navigation, panic_report, pick_invocation, run_core, spawn_named,
    stage_ends, terminal_region, which_key, window, zoom_source_section,
};
use super::{
    presenter::{ScreenPresenter, TerminalGuard},
    resize_events::WinchFlag,
};
use crate::document::OutlineDocument;
use crate::mode::ModeCapabilities as _;
use crossterm::terminal;
use pere_text::fs::xdg_dir;
use std::{
    collections::VecDeque,
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
    time::Instant,
};

#[cfg(target_os = "linux")]
#[path = "bootstrap/code_pages.rs"]
mod code_pages;
// macOS and browser/WASI builds leave executable residency to their platform.

/// Filesystem locations are captured in `cli::run` before dispatch.
/// Application-owned path queries use these captures. The ignore dependency
/// retains its documented live-environment exception for Git config discovery.
pub(super) struct StartupPaths {
    shared: std::sync::Arc<crate::paths::StartupPaths>,
    pub(super) config_dir: Option<PathBuf>,
    pub(super) state_dir: Option<PathBuf>,
    #[cfg(feature = "ext")]
    extension_cache: Result<PathBuf, String>,
    pub(super) faces_file: Option<(PathBuf, bool)>,
    /// The README that `*help*` links, resolved from the executable's
    /// location; installs do not move during a session.
    pub(super) readme: Option<PathBuf>,
}

impl StartupPaths {
    /// `working_directory` and `executable` are the process's own at startup;
    /// the viewer has no `cd` and its executable does not move.
    fn capture(
        mut var: impl FnMut(&str) -> Option<std::ffi::OsString>,
        working_directory: io::Result<PathBuf>,
        executable: Option<&Path>,
    ) -> Self {
        let home = var("HOME").map(PathBuf::from);
        #[cfg(feature = "ext")]
        let extension_cache = pere_ext::ArtifactCache::default_root(
            var("XDG_CACHE_HOME").as_deref(),
            home.as_deref(),
        );
        // Match ignore's home resolution, including the account fallback.
        #[allow(deprecated)]
        let git_home = std::env::home_dir();
        let shared = std::sync::Arc::new(crate::paths::StartupPaths::new(
            home,
            git_home.as_deref(),
            working_directory.map_err(|error| error.to_string()),
            &mut var,
        ));
        let home = shared.home.as_deref();
        let config_dir = xdg_dir(var("XDG_CONFIG_HOME").as_deref(), home, ".config")
            .map(|dir| dir.join("peregrine"));
        let state_dir = xdg_dir(var("XDG_STATE_HOME").as_deref(), home, ".local/state")
            .map(|dir| dir.join("peregrine"));
        let faces_file = var("PERE_FACES")
            .filter(|value| !value.is_empty())
            .map(|value| (PathBuf::from(value), true))
            .or_else(|| {
                config_dir
                    .as_ref()
                    .map(|dir| (dir.join("faces.toml"), false))
            });
        let readme = super::help::readme_target(executable.and_then(Path::parent));
        Self {
            shared,
            config_dir,
            state_dir,
            #[cfg(feature = "ext")]
            extension_cache,
            faces_file,
            readme,
        }
    }

    /// A test process's startup keeps only fixture state and config
    /// directories (`test_fixtures::drop_user_directories`), and the faces
    /// file only when it is explicit or in a kept config directory.
    #[cfg(test)]
    fn without_user_directories(mut self) -> Self {
        crate::test_fixtures::drop_user_directories(&mut self.state_dir, &mut self.config_dir);
        if self.config_dir.is_none() {
            self.faces_file.take_if(|(_, explicit)| !*explicit);
        }
        self
    }
}

/// Capture before dispatch can start workers, including non-viewer commands.
pub(crate) fn capture_startup_environment() {
    Environment::capture();
    // A transport token, with no listener, hardware detection or placement.
    // Startup workers retain it until terminal ownership binds the doorbell.
    crate::wake::NotificationContext::capture();
}

pub(super) fn startup_paths() -> &'static StartupPaths {
    &Environment::capture().paths
}

/// The system time zone with its rules, resolved once per process.
static TIME_ZONE: std::sync::OnceLock<jiff::tz::TimeZone> = std::sync::OnceLock::new();

/// The system time zone with its rules. The startup capture resolves an
/// explicit `TZ`; otherwise the first caller reads `/etc/localtime`, and a
/// caller that arrives while another is reading waits for that result.
pub(super) fn time_zone() -> &'static jiff::tz::TimeZone {
    Environment::capture();
    TIME_ZONE
        .get_or_init(|| super::local_time::localtime_zone(Path::new(super::local_time::LOCALTIME)))
}

/// Resolve the system zone on a pool thread, so the viewer's first local time
/// usually finds it ready instead of reading `/etc/localtime` itself.
pub(super) fn prefetch_time_zone() {
    if TIME_ZONE.get().is_none() {
        let _ = crate::worker::try_spawn_named("time zone", || {
            time_zone();
        });
    }
}

/// One viewer startup snapshot. Owners receive only the policy fields they need;
/// this never replaces or filters the environment inherited by child commands.
struct Environment {
    paths: StartupPaths,
    terminal: super::presenter::TerminalCapabilities,
    tmux_pane: Option<std::ffi::OsString>,
    directory_prefetch: bool,
    editor: [Option<String>; 4],
    zoxide: std::sync::Arc<super::zoxide::Settings>,
    pool_affinity: bool,
    pool_affinity_error: Option<String>,
    ui_active_wait: bool,
    ui_wait_hint: Option<u32>,
}
const EDITOR_ENVIRONMENT: [&str; 4] = [
    "PERE_EDITOR",
    "FZFX_EDITOR",
    "EDITOR",
    "FZFX_EDITOR_HANDLE_POS_ARGS_LIKE",
];
fn supports_scroll_regions(
    wasix: bool,
    tmux: bool,
    term: Option<&str>,
    kitty: bool,
    program: Option<&str>,
) -> bool {
    if wasix {
        return false;
    }
    tmux || (term == Some("xterm-kitty") && kitty)
        || (program == Some("WezTerm") && matches!(term, Some("xterm-256color" | "wezterm")))
}

impl Environment {
    fn capture() -> &'static Self {
        static ENVIRONMENT: std::sync::OnceLock<Environment> = std::sync::OnceLock::new();
        ENVIRONMENT.get_or_init(|| {
            let paths = StartupPaths::capture(
                |name| std::env::var_os(name),
                std::env::current_dir(),
                std::env::current_exe().ok().as_deref(),
            );
            #[cfg(test)]
            let paths = paths.without_user_directories();
            let mut environment = Self::from_environment(paths, |name| std::env::var_os(name));
            crate::paths::capture_startup_paths(std::sync::Arc::clone(&environment.paths.shared));
            // jiff resolves an explicit `TZ` (a name, rule or path) here,
            // while the environment is read. Without one, `time_zone` reads
            // the one `/etc/localtime` file when first asked, skipping jiff's
            // walk of the whole zoneinfo tree. A later change of `TZ` or
            // `/etc/localtime` is not followed until restart.
            if std::env::var_os("TZ").is_some() {
                TIME_ZONE.get_or_init(jiff::tz::TimeZone::system);
            }
            environment.pool_affinity_error =
                crate::worker::capture_pool_affinity(environment.pool_affinity)
                    .err()
                    .map(|error| format!("CPU affinity: {error}"));
            environment
        })
    }

    fn from_environment(
        paths: StartupPaths,
        mut var: impl FnMut(&str) -> Option<std::ffi::OsString>,
    ) -> Self {
        let tmux = var("TMUX").is_some();
        let term = var("TERM");
        let program = var("TERM_PROGRAM");
        let kitty = var("KITTY_WINDOW_ID").is_some();
        let terminal = super::presenter::TerminalCapabilities {
            tmux,
            focus_preservation: crate::platform::focus_preservation(
                var("PERE_TERMINAL_FOCUS_PRESERVATION").as_deref(),
            ),
            scroll_regions: supports_scroll_regions(
                cfg!(all(target_os = "wasi", target_vendor = "wasmer")),
                tmux,
                term.as_deref().and_then(std::ffi::OsStr::to_str),
                kitty,
                program.as_deref().and_then(std::ffi::OsStr::to_str),
            ),
        };
        let tmux_pane = var("TMUX_PANE").filter(|_| tmux);
        let directory_prefetch =
            var("PERE_DIRECTORY_PREFETCH").as_deref() == Some(std::ffi::OsStr::new("1"));
        let editor = std::array::from_fn(|index| {
            var(EDITOR_ENVIRONMENT[index]).and_then(|value| value.into_string().ok())
        });
        let zoxide = std::sync::Arc::new(super::zoxide::Settings::from_environment(
            |name| {
                if name == "HOME" {
                    paths
                        .shared
                        .home
                        .as_ref()
                        .map(|home| home.as_os_str().to_owned())
                } else {
                    var(name)
                }
            },
            paths.shared.working_directory.clone(),
        ));
        let ui_active_wait =
            var("PERE_UI_ACTIVE_WAIT").as_deref() != Some(std::ffi::OsStr::new("off"));
        let ui_wait_hint = crate::wake::wait_hint(var("PERE_UI_WAIT_HINT").as_deref());
        let pool_affinity =
            var("PERE_WORKER_AFFINITY").as_deref() == Some(std::ffi::OsStr::new("pool"));
        Self {
            paths,
            terminal,
            tmux_pane,
            directory_prefetch,
            editor,
            zoxide,
            pool_affinity,
            pool_affinity_error: None,
            ui_active_wait,
            ui_wait_hint,
        }
    }

    fn editor_provider(
        &self,
        settings: external::editor::Settings,
    ) -> Result<std::sync::Arc<external::editor::Provider>, String> {
        external::editor::Provider::capture(
            |name| {
                EDITOR_ENVIRONMENT
                    .iter()
                    .position(|key| *key == name)
                    .and_then(|index| self.editor[index].clone())
            },
            settings,
        )
    }
}

/// The one startup recorder and request carried through initial file loading.
pub(crate) struct EarlyStartup {
    telemetry: Telemetry,
    request: super::startup_timing::Request,
}

impl EarlyStartup {
    pub(crate) fn start_if_requested(
        full_usage: bool,
        target: Option<&InitialTarget>,
        zoom: bool,
        build: crate::BuildIdentity,
    ) -> io::Result<Option<Self>> {
        if !full_usage {
            return Ok(None);
        }
        let request = super::startup_timing::Request::new(target, zoom);
        let telemetry = Telemetry::start(Some(true), build)?;
        Ok(Some(Self { telemetry, request }))
    }

    pub(crate) fn enter(&self) -> crate::event_trace::ContextGuard {
        crate::event_trace::context_guard(self.request.context)
    }

    pub(crate) fn full_usage(&self) -> bool {
        self.telemetry.interaction_timing.full_usage()
    }
}

pub(crate) struct FileStartup<'a> {
    pub duplicate: Option<&'a crate::paths::DuplicateId>,
    pub extra_files: &'a [PathBuf],
    pub fps: Option<super::FpsPolicy>,
    pub escape_time: Option<u64>,
    pub early: Option<EarlyStartup>,
    pub full_usage: Option<bool>,
    /// The application's catalog: it selected the initial resource's mode,
    /// and the session is built with it.
    pub catalog: &'a std::sync::Arc<pere_core::mode::Catalog>,
    /// The running executable, which the disk log records.
    pub build: crate::BuildIdentity,
    /// Where the session writes its result at exit (`--result-file`).
    pub result_file: Option<crate::session_result::ResultFile>,
}

pub(crate) fn run(
    source: &crate::document::Prepared,
    path: &Path,
    target: Option<InitialTarget>,
    source_location: Option<ResolvedSource>,
    zoom: bool,
    options: FileStartup<'_>,
) -> io::Result<()> {
    let (telemetry, startup_request) = options.early.map_or((None, None), |early| {
        (Some(early.telemetry), Some(early.request))
    });
    run_interactive(
        source,
        path,
        target,
        zoom,
        Startup {
            telemetry,
            startup_request,
            full_usage: options.full_usage,
            initial_mode_runtime: Some(source.runtime.clone()),
            source_location,
            duplicate: options.duplicate,
            extra_files: options.extra_files,
            fps: options.fps,
            escape_time: options.escape_time,
            result_file: options.result_file,
            ..Startup::new(options.catalog.clone(), options.build)
        },
    )
}

pub(crate) fn run_frontend(
    uri: String,
    fps: Option<super::FpsPolicy>,
    escape_time: Option<u64>,
    catalog: std::sync::Arc<pere_core::mode::Catalog>,
    build: crate::BuildIdentity,
) -> io::Result<()> {
    let path = Path::new("*frontend*");
    let empty = OutlineDocument::from_projection(
        catalog.fallback(),
        crate::document::Projection::plain(std::borrow::Cow::Borrowed("")),
    )
    .expect("inert frontend placeholder");
    run_interactive(
        &empty,
        path,
        None,
        false,
        Startup {
            frontend_uri: Some(uri),
            fps,
            escape_time,
            ..Startup::new(catalog, build)
        },
    )
}

/// Make the controlling terminal the viewer's standard input, after
/// standard input was read as the document: keys, the terminal checks and
/// the hangup watcher all use descriptor 0.
pub(crate) fn take_terminal_input() -> io::Result<()> {
    key_input::use_controlling_terminal()
}

pub(crate) fn run_directory_launcher(
    launch: entry_view::EntryLaunch,
    fps: Option<super::FpsPolicy>,
    escape_time: Option<u64>,
    result_file: Option<crate::session_result::ResultFile>,
    catalog: std::sync::Arc<pere_core::mode::Catalog>,
    build: crate::BuildIdentity,
) -> io::Result<()> {
    let launcher = launch.invocation_directory.join(crate::mode::LAUNCHER_NAME);
    // Root resolution and the first directory read overlap terminal setup and
    // session construction; the prefetch's spans need the recorder first.
    let startup_request = super::startup_timing::Request::new(None, false);
    let telemetry = Telemetry::start(None, build)?;
    let entry_prefetch = {
        let _context = crate::event_trace::context_guard(startup_request.context);
        launch.prefetch()
    };
    let empty = OutlineDocument::from_projection(
        catalog.fallback(),
        crate::document::Projection::plain(std::borrow::Cow::Borrowed("")),
    )
    .expect("empty startup projection has no source mappings");
    run_interactive(
        &empty,
        &launcher,
        None,
        false,
        Startup {
            telemetry: Some(telemetry),
            startup_request: Some(startup_request),
            entry_launch: Some(launch),
            entry_prefetch,
            fps,
            escape_time,
            result_file,
            ..Startup::new(catalog, build)
        },
    )
}

pub(super) struct Startup<'a> {
    /// Configuration and an installed trace recorder, when the launch had to
    /// start them before work it spawns ahead of [`initialize`].
    telemetry: Option<Telemetry>,
    initial_mode_runtime: Option<crate::mode::runtime::Runtime>,
    initial_source_job: Option<WorkerJob<SourceView>>,
    startup_request: Option<super::startup_timing::Request>,
    full_usage: Option<bool>,
    source_location: Option<ResolvedSource>,
    entry_launch: Option<entry_view::EntryLaunch>,
    /// The launcher's first read, started before terminal setup.
    entry_prefetch: Option<entry_view::LaunchPrefetch>,
    duplicate: Option<&'a crate::paths::DuplicateId>,
    extra_files: &'a [PathBuf],
    frontend_uri: Option<String>,
    pick: Option<crate::pick::Options>,
    terminal_height: Option<terminal_region::Height>,
    fps: Option<super::FpsPolicy>,
    escape_time: Option<u64>,
    escape_window: Option<std::time::Duration>,
    initial_zoxide_query: Option<String>,
    zoxide_choice: super::ZoxideChoice,
    /// Where the session writes its result at exit (`--result-file`); the
    /// session then opens on the controlling terminal whatever stdout is.
    result_file: Option<crate::session_result::ResultFile>,
    /// The running executable, for the disk log when [`Telemetry`] starts
    /// here rather than in the launch.
    build: crate::BuildIdentity,
    /// The application's catalog, which the session's command registry and
    /// key bindings are built from.
    catalog: std::sync::Arc<pere_core::mode::Catalog>,
}

impl Startup<'_> {
    /// A launch of `build` with the application's `catalog` and nothing else
    /// set, for `..` in the launch functions.
    fn new(catalog: std::sync::Arc<pere_core::mode::Catalog>, build: crate::BuildIdentity) -> Self {
        Self {
            telemetry: None,
            initial_mode_runtime: None,
            initial_source_job: None,
            startup_request: None,
            full_usage: None,
            source_location: None,
            entry_launch: None,
            entry_prefetch: None,
            duplicate: None,
            extra_files: &[],
            frontend_uri: None,
            pick: None,
            terminal_height: None,
            fps: None,
            escape_time: None,
            escape_window: None,
            initial_zoxide_query: None,
            zoxide_choice: super::ZoxideChoice::Continue,
            result_file: None,
            build,
            catalog,
        }
    }

    /// A launch with the test fixture catalog and the dev identity.
    #[cfg(test)]
    pub(in crate::tui) fn for_test() -> Self {
        Self::new(crate::test_fixtures::catalog(), crate::BuildIdentity::DEV)
    }
}

#[cfg(test)]
pub(super) fn scripted_source_startup(job: WorkerJob<SourceView>) -> Startup<'static> {
    Startup {
        initial_source_job: Some(job),
        ..Startup::for_test()
    }
}

#[cfg(test)]
pub(super) fn scripted_pick_startup(
    launch: entry_view::EntryLaunch,
    options: crate::pick::Options,
) -> Startup<'static> {
    Startup {
        entry_launch: Some(launch.with_pick_options(&options)),
        pick: Some(options),
        ..Startup::for_test()
    }
}

/// [`scripted_pick_startup`] opening in the zoxide menu, as `run_pick` does
/// for `--zoxide`: the initial query seeds the menu.
#[cfg(test)]
pub(super) fn scripted_zoxide_pick_startup(
    launch: entry_view::EntryLaunch,
    mut options: crate::pick::Options,
    choice: super::ZoxideChoice,
) -> Startup<'static> {
    let query = std::mem::take(&mut options.initial_query);
    Startup {
        initial_zoxide_query: Some(query),
        zoxide_choice: choice,
        ..scripted_pick_startup(launch, options)
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "each is a pick option, or the application's catalog and identity every launch takes"
)]
pub(crate) fn run_pick(
    launch: entry_view::EntryLaunch,
    mut options: crate::pick::Options,
    terminal_height: Option<terminal_region::Height>,
    fps: Option<super::FpsPolicy>,
    escape_time: Option<u64>,
    zoxide: Option<super::ZoxideChoice>,
    catalog: std::sync::Arc<pere_core::mode::Catalog>,
    build: crate::BuildIdentity,
) -> io::Result<crate::pick::Outcome> {
    let initial_zoxide_query = zoxide.map(|_| std::mem::take(&mut options.initial_query));
    let launch = launch.with_pick_options(&options);
    let path = launch.invocation_directory.join(crate::mode::LAUNCHER_NAME);
    let empty = OutlineDocument::from_projection(
        catalog.fallback(),
        crate::document::Projection::plain(std::borrow::Cow::Borrowed("")),
    )
    .expect("empty picker startup projection");
    run_session(
        &empty,
        &path,
        None,
        false,
        Startup {
            entry_launch: Some(launch),
            pick: Some(options),
            terminal_height,
            fps,
            escape_time,
            initial_zoxide_query,
            zoxide_choice: zoxide.unwrap_or_default(),
            ..Startup::new(catalog, build)
        },
    )
}

fn run_interactive(
    source: &OutlineDocument,
    path: &Path,
    target: Option<InitialTarget>,
    zoom: bool,
    startup: Startup<'_>,
) -> io::Result<()> {
    run_session(source, path, target, zoom, startup).map(|_| ())
}

fn run_session(
    source: &OutlineDocument,
    path: &Path,
    target: Option<InitialTarget>,
    zoom: bool,
    mut startup: Startup<'_>,
) -> io::Result<crate::pick::Outcome> {
    // A pick, and a session that writes a result file, draw on the
    // controlling terminal whatever stdout is (`$(...)` captures it).
    let mut output = if startup.pick.is_some() || startup.result_file.is_some() {
        UiOutput::controlling_terminal()?
    } else {
        if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "interactive Org explorer needs a terminal",
            ));
        }
        UiOutput::stdout()
    };
    let telemetry = startup
        .telemetry
        .take()
        .map_or_else(|| Telemetry::start(startup.full_usage, startup.build), Ok)?;
    let escape_window = config::resolve_escape_time(
        startup.escape_time,
        telemetry.config.escape_time,
        telemetry.environment.terminal.tmux,
    );
    startup.escape_window = Some(escape_window);
    startup.telemetry = Some(telemetry);
    // Cleanup guards clone the transport before initialize constructs the session.
    output.tmux = Environment::capture().terminal.tmux;
    // Initialize the WASIX event descriptor before a fatal-signal callback
    // can publish a wake; initialization may allocate and acquire a lock.
    #[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
    crossterm::event::wake()?;
    let _fatal = fatal_signal::FatalSignals::register();
    key_input::watch_for_hangup();
    let result = panic_report::run_capturing(|| {
        let guard = TerminalGuard::new(&output)?;
        let input = key_input::Session::start(
            Environment::capture().ui_active_wait,
            Environment::capture().ui_wait_hint,
            escape_window,
        )?;
        let final_quit = startup.pick.is_none();
        let (result, report) =
            run_core(source, path, target, zoom, startup, &mut output, final_quit);
        drop(input);
        let cleanup = guard.finish();
        if let Some(message) = report.message() {
            let _ = writeln!(io::stderr(), "{message}");
        }
        match result {
            Ok(outcome) => cleanup.map(|_| outcome),
            Err(error) => Err(error),
        }
    });
    // Workers may still wait on children (a project scan, git, delta);
    // they must not outlive the viewer, whether it quit or panicked.
    async_open::kill_child_groups();
    // Input ending (the terminal closed, or a fatal signal noticed while the
    // loop waited) is a quit, not a failure to report to a dead terminal.
    let result = match result {
        Err(error) if key_input::is_input_ended(&error) => Ok(crate::pick::Outcome::Cancelled),
        other => other,
    };
    // A fatal signal ended the loop as a quit; now end as the signal would.
    fatal_signal::die();
    result
}

/// The viewer on a source file, at `target`, or narrowed to it with `zoom`
/// as printed `--zoom` output is ([`crate::headless::print_source_outline`]).
pub(crate) fn run_source(
    path: &Path,
    envelope: crate::loading::Envelope,
    target: Option<InitialTarget>,
    zoom: bool,
    options: FileStartup<'_>,
) -> io::Result<()> {
    if options.result_file.is_none() && (!io::stdin().is_terminal() || !io::stdout().is_terminal())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "source viewer needs a terminal",
        ));
    }
    let (early_telemetry, startup_request) = match options.early {
        Some(early) => (Some(early.telemetry), early.request),
        None => (
            None,
            super::startup_timing::Request::new(target.as_ref(), zoom),
        ),
    };
    let (width, height) = terminal::size()?;
    let mut link = FileLink {
        // The raw spelling the resource was loaded from: it stays the visit,
        // while the loader proves the canonical identity (window plan,
        // decision-resource-alias-identity).
        path: path.to_owned(),
        revision: None,
        line: None,
        search: None,
        column: None,
    };
    let mut zoom_target = None;
    let mut source_location = None;
    match target {
        Some(InitialTarget::Jump(jump)) if zoom => zoom_target = Some(jump),
        Some(InitialTarget::Source { .. }) if zoom => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "--zoom needs --jump",
            ));
        }
        Some(InitialTarget::Jump(JumpTarget::Line(line))) => link.line = Some(line),
        Some(InitialTarget::Search(query)) => link.search = Some(query),
        Some(InitialTarget::Source { line, column }) => {
            // Resolution waits for the immutable resource on the opening worker.
            source_location = Some((line, column));
        }
        Some(InitialTarget::Jump(JumpTarget::Heading(query))) => {
            link.line = crate::source_outline::resolve_target_in(
                envelope.mode,
                &envelope.resource.bytes,
                &format!("heading:{query}"),
            )
            .map_err(io::Error::other)?;
        }
        Some(InitialTarget::Jump(_)) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "source files support line and heading jump targets",
            ));
        }
        None => {}
    }
    // The open job's spans need the recorder installed before it starts.
    let telemetry = match early_telemetry {
        Some(telemetry) => telemetry,
        None => Telemetry::start(options.full_usage, options.build)?,
    };
    let job = {
        let _context = crate::event_trace::context_guard(startup_request.context);
        async_open::prepare_initial_source_from_envelope(
            link,
            envelope,
            options.catalog.clone(),
            zoom_target,
            source_location,
            width as usize,
            height as usize,
        )
    };
    let empty = OutlineDocument::from_projection(
        options.catalog.fallback(),
        crate::document::Projection::plain(std::borrow::Cow::Borrowed("")),
    )
    .expect("empty startup projection has no source mappings");
    run_interactive(
        &empty,
        path,
        None,
        false,
        Startup {
            telemetry: Some(telemetry),
            initial_source_job: Some(job),
            startup_request: Some(startup_request),
            extra_files: options.extra_files,
            fps: options.fps,
            escape_time: options.escape_time,
            result_file: options.result_file,
            ..Startup::new(options.catalog.clone(), options.build)
        },
    )
}

/// The configuration and the interaction trace recorder, started together.
pub(super) struct Telemetry {
    environment: &'static Environment,
    config: config::Config,
    startup_disk_log: Option<disk_log::DiskLog>,
    interaction_timing: super::interaction_timing::Tracker,
    affinity_message: Option<String>,
    affinity_warning: Option<String>,
}

impl Telemetry {
    fn start(full_usage: Option<bool>, build: crate::BuildIdentity) -> io::Result<Self> {
        let environment = Environment::capture();
        // The first frame's modified labels need the zone; resolve it while
        // configuration, terminal and document setup run.
        prefetch_time_zone();
        // Start this dedicated writer before UI placement, so it inherits the
        // original mask without changing the writer's queue or lifecycle.
        let mut config = config::startup().clone();
        let startup_disk_log = config
            .log_dir
            .take()
            .map(|dir| disk_log::DiskLog::start(dir, build));
        let (mut affinity, mut affinity_warning) = match crate::worker::UiAffinity::capture() {
            Ok(plan) => (plan, None),
            Err(error) => (None, Some(format!("CPU affinity: {error}"))),
        };
        affinity_warning = affinity_warning.or_else(|| environment.pool_affinity_error.clone());
        if let Some(plan) = &affinity
            && let Err(error) = plan.apply_ui(external::push_notice)
        {
            affinity_warning = Some(format!(
                "UI CPU affinity: {error}; using inherited placement"
            ));
            affinity = None;
        }
        let mut interaction_timing = super::interaction_timing::Tracker::default();
        let collector_warning = interaction_timing
            .start(config.telemetry, affinity.clone(), full_usage)
            .map_err(io::Error::other)?;
        let affinity_message =
            affinity.map(|plan| plan.applied_message(collector_warning.is_none()));
        affinity_warning = affinity_warning.or(collector_warning);
        Ok(Self {
            environment,
            config,
            startup_disk_log,
            interaction_timing,
            affinity_message,
            affinity_warning,
        })
    }
}

/// A cold construction result, immediately unpacked by the event loop.
/// Jobs and paths here are launch continuations, never another runtime owner.
pub(super) struct Initialized<'a> {
    pub runtime: frame_state::SessionRuntime,
    pub frame_scratch: super::frame_present::FrameScratch,
    pub winch: WinchFlag,
    pub start_path: PathBuf,
    pub root_path: PathBuf,
    pub recent_files: Vec<PathBuf>,
    pub pending_initial_source: Option<WorkerJob<SourceView>>,
    pub pending_entries: Option<entry_view::Opening>,
    pub frontend_uri: Option<String>,
    pub extras: DeferredExtras<'a>,
}

/// Extra files and executable prefaulting may start once, after a usable frame
/// was successfully presented. The prefault job stays owned until session exit.
/// The runner keeps the successful-presentation admission site explicit; no
/// frame is presented while the initial source is still opening.
#[derive(Default)]
pub(super) struct DeferredExtras<'a> {
    files: Option<&'a [PathBuf]>,
    #[cfg(target_os = "linux")]
    _code_pages: Option<WorkerJob<()>>,
}

impl<'a> DeferredExtras<'a> {
    fn new(files: &'a [PathBuf]) -> Self {
        Self {
            files: Some(files),
            #[cfg(target_os = "linux")]
            _code_pages: None,
        }
    }

    /// The first call also starts the worker pool's resident threads, parked:
    /// the first frame is out, and later work finds a warm thread.
    pub(super) fn after_present(
        &mut self,
        start_path: &Path,
    ) -> Option<navigation::StartupBuffers> {
        if self.files.is_some() {
            crate::worker::prewarm();
            #[cfg(target_os = "linux")]
            {
                self._code_pages = Some(WorkerJob::spawn(
                    "Executable code pages",
                    code_pages::populate,
                ));
            }
        }
        self.take_ready()
            .map(|files| navigation::StartupBuffers::start(files, start_path))
    }

    fn take_ready(&mut self) -> Option<&'a [PathBuf]> {
        self.files.take().filter(|files| !files.is_empty())
    }
}

// Keep the session's large construction temporaries out of resident UI frames.
#[inline(never)]
pub(super) fn initialize<'a>(
    source: &OutlineDocument,
    path: &Path,
    target: Option<&InitialTarget>,
    zoom: bool,
    startup: Startup<'a>,
    output: &mut UiOutput,
) -> io::Result<Box<Initialized<'a>>> {
    let Telemetry {
        environment,
        config,
        startup_disk_log,
        mut interaction_timing,
        affinity_message,
        affinity_warning,
    } = match startup.telemetry {
        Some(telemetry) => telemetry,
        None => Telemetry::start(startup.full_usage, startup.build)?,
    };
    let Startup {
        telemetry: _,
        initial_mode_runtime,
        initial_source_job,
        startup_request,
        full_usage: _,
        source_location,
        mut entry_launch,
        entry_prefetch,
        duplicate,
        extra_files,
        frontend_uri,
        pick,
        terminal_height,
        fps,
        escape_time: _,
        escape_window: resolved_escape_window,
        initial_zoxide_query,
        zoxide_choice,
        result_file,
        build: _,
        catalog,
    } = startup;
    let escape_window = resolved_escape_window.unwrap_or_else(|| {
        config::resolve_escape_time(None, config.escape_time, environment.terminal.tmux)
    });
    let startup_request =
        startup_request.unwrap_or_else(|| super::startup_timing::Request::new(target, zoom));
    interaction_timing.startup(
        startup_request.context,
        super::LAUNCHED.get().copied().unwrap_or_else(Instant::now),
    );
    startup_request.record(path);
    let _startup_context = crate::event_trace::context_guard(startup_request.context);
    let provider_setup = crate::event_trace::stage("startup provider/input setup");
    let editor_provider = environment.editor_provider(config.editor);
    let tmux = environment.terminal.tmux;
    let tmux_pane = environment.tmux_pane.clone();
    let directory_prefetch = environment.directory_prefetch;
    let state_dir = environment.paths.state_dir.clone();
    super::zoxide::capture_startup_settings(std::sync::Arc::clone(&environment.zoxide));
    output.tmux = tmux;
    super::key_input::prepare(escape_window);
    drop(provider_setup);
    let terminal_geometry = crate::event_trace::stage("startup terminal geometry");
    // Before the first size query, so a resize from here on is never lost.
    let winch = WinchFlag::register();
    output.request_height(terminal_height);
    if terminal_height.is_some() {
        #[cfg(test)]
        if !output.is_memory() {
            external::enter_terminal(output)?;
        }
        #[cfg(not(test))]
        external::enter_terminal(output)?;
    }
    let (width, height) = output.size()?;
    // The one terminal size for this session. Every resize event updates it
    // before dispatch; views, pickers, jobs and the presenter all read it.
    let screen = ScreenSize {
        width: width as usize,
        height: height as usize,
    };
    drop(terminal_geometry);
    let session_construction = crate::event_trace::stage("startup session construction");
    let fast_section = large_file_section(source, target, zoom)?;
    let stages = if target.is_some() {
        vec![source.len()]
    } else {
        stage_ends(source)
    };
    let first = stages[0];
    let keymap = Keymap::document_defaults(catalog);
    let mode_runtime = initial_mode_runtime
        .clone()
        .unwrap_or_else(|| source.mode().create_runtime(path, &keymap.registry().modes));
    let mut app = if zoom || fast_section.is_some() {
        let target = target
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "--zoom needs --jump"))?;
        let section = if let Some(section) = fast_section {
            section
        } else {
            zoom_source_section(source, target)?
        };
        let start =
            pere_text::checked_substr_range(source, section, "section borrows from source").start;
        let mut app = App::from_document_with_runtime(
            &source.section(start..start + section.len()),
            path,
            width as usize,
            height as usize,
            mode_runtime.clone(),
        );
        app.source_byte_base = start;
        app.source_line_base = source.as_bytes()[..start]
            .iter()
            .filter(|byte| **byte == b'\n')
            .count();
        app.total_source_lines = if zoom { source.lines().count() } else { 0 };
        app.buffer.set_title(document_title(source));
        match target {
            InitialTarget::Jump(JumpTarget::Line(line)) => {
                app.apply_initial_target(&InitialTarget::Jump(JumpTarget::Line(
                    line - app.source_line_base,
                )))?;
            }
            InitialTarget::Jump(JumpTarget::Anchor(anchor)) => {
                app.apply_initial_target(&InitialTarget::Jump(JumpTarget::Anchor(anchor.clone())))?;
            }
            _ => {}
        }
        app
    } else {
        let mut app = App::from_document_with_runtime(
            &source.section(0..first),
            path,
            width as usize,
            height as usize,
            mode_runtime.clone(),
        );
        if stages.len() > 1 {
            app.total_source_lines = 0;
        }
        if let Some(source_location) = source_location {
            let mark = initial_source_mark(path, source_location);
            if !buffer::LandOnMark::land_on_mark(&mut app, &mark) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "source position has no display row",
                ));
            }
        } else if let Some(target) = target {
            app.apply_initial_target(target)?;
        }
        app
    };
    if terminal_height.is_none() {
        #[cfg(test)]
        if !output.is_memory() {
            external::enter_terminal(output)?;
        }
        #[cfg(not(test))]
        external::enter_terminal(output)?;
    }
    let background_ends: Vec<_> = if fast_section.is_some() {
        vec![source.len()]
    } else {
        stages.into_iter().skip(1).collect()
    };
    let stage_rx = if !background_ends.is_empty() {
        app.loading = Some((if fast_section.is_some() { 0 } else { first }, source.len()));
        let (tx, rx) = crate::worker::ui_channel(crate::wake::WORKER_RESULTS);
        let owned_source = source.clone();
        let owned_path = path.to_owned();
        spawn_named("pere-stage-render", move || {
            for end in background_ends {
                let mut prepared = App::from_document_with_runtime(
                    &owned_source.section(0..end),
                    &owned_path,
                    width as usize,
                    height as usize,
                    mode_runtime.clone(),
                );
                prepared.loading = (end < owned_source.len()).then_some((end, owned_source.len()));
                if tx.publish(prepared).is_err() {
                    break;
                }
            }
        });
        Some(rx.into())
    } else {
        None
    };
    let mut redraw = frame_state::Repaint::default();
    redraw.request();
    let input_burst = 0;
    let frame = Canvas::default();
    let presenter = ScreenPresenter::with_capabilities(environment.terminal);
    // When the last successfully presented frame started; cadence includes its work.
    let last_frame: Option<Instant> = None;
    let wheel_ramp = WheelRamp::default();
    let wheel_window = None;
    let page_ramp = PageRamp::default();
    let deferred_event: Option<super::interaction_input::InputEvent> = None;
    let deferred_command: Option<ViewCommand> = None;
    // The launch spelling, as loaded; no UI-thread path resolution.
    let start_path = path.to_owned();
    let root_path = entry_launch.as_ref().map_or_else(
        || start_path.clone(),
        |launch| launch.invocation_directory.clone(),
    );
    // What the window shows, its history and mark ring, and the buffers it
    // has left. Every file switch goes through `Navigation::switch_buffer`.
    let mut nav = Navigation::new_initial(
        keymap.registry().clone(),
        app,
        stage_rx,
        zoom,
        start_path.clone(),
        initial_source_job.is_some(),
    );
    nav.tmux_pane = tmux_pane;
    nav.entry_prefetch = super::entry_view::speculative::SpeculativeOpen::new(directory_prefetch);
    let file_monitor = file_monitor::FileMonitor::default();
    let mouse_layout = nav.app.frame_layout();
    nav.source_layout = super::line_wrap::Defaults {
        style: config.source_line_wrap_style,
    };
    nav.app.configure_source_layout(nav.source_layout);
    let input_frame = window::Frame::with_min_columns(
        mouse_layout.frame,
        mouse_layout.window,
        config.windows_min_width,
    );
    let pending_initial_source = initial_source_job;
    // Input given while the first source file opens, or while a command
    // waits for a stage (`Navigation::stage_wait`), replayed in order once
    // the file is shown or the command has run.
    let typeahead: VecDeque<super::interaction_input::InputEvent> =
        VecDeque::with_capacity(super::input_orchestration::MAX_TYPEAHEAD);
    // The one minibuffer menu or panel over the window, if any.
    let overlay = Overlay::None;

    let recent_files = if entry_launch.is_some() {
        Vec::new()
    } else {
        vec![root_path.clone()]
    };
    let mut messages = MessageLog::default();
    if let Some(disk_log) = startup_disk_log {
        messages.enable_disk_log(disk_log);
    }
    messages.push(key_input::startup_wait_message().to_owned());
    if let Some(message) = affinity_message {
        messages.push(message);
    }
    if let Some(warning) = affinity_warning {
        messages.push_warning(warning);
    }
    for problem in config.problems {
        messages.push_warning(format!("Config: {problem}"));
    }
    if entry_launch.is_some() {
        messages.push(format!(
            "Choose a file in {}",
            display_home_path(&root_path)
        ));
    } else if pending_initial_source.is_some() {
        messages.push(format!("Opening {}…", display_home_path(&start_path)));
    } else {
        messages.push_opened(&start_path);
    }
    // The warning of the lookup that chose this file, shown on the first frame.
    if let Some(duplicate) = duplicate {
        announce_duplicate_id(&mut nav, &mut messages, duplicate);
    }
    announce_face_problems(&mut nav, &mut messages, crate::tui::theme::take_problems());
    let last_echo_path: Option<PathBuf> = None;
    let echo_notice: Option<(String, Option<Instant>)> = None;
    let echo_pulse: Option<LinkPulse> = None;
    let last_position_key: Option<(PathBuf, bool, usize)> = None;
    let position_notice: Option<PositionNotice> = None;
    let last_position_phase = 13;
    let mtime_notice: Option<PositionNotice> = None;
    let last_mtime_phase = 3;
    let position_echo = String::with_capacity(96);
    let mtime_echo = String::with_capacity(96);
    let echo_line = String::with_capacity(256);
    let which_key_due: Option<Instant> = None;
    let which_key_visible = false;
    // The frame in progress, from its input to its present; the first is
    // measured from launch.
    let frame_timer = FrameTimer::at_launch(Instant::now());
    let initial_resource = if frontend_uri.is_some() {
        frame_state::InitialResource::waiting(
            nav.selected_id.expect("frontend bootstrap is registered"),
            Instant::now(),
        )
    } else {
        frame_state::InitialResource::default()
    };
    let navigation_defaults = std::sync::Arc::new(crate::resource::NavigationContext {
        directory: match entry_launch.as_ref() {
            Some(launch) => launch.invocation_directory.clone(),
            None => crate::paths::working_directory()
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::NotFound,
                        "could not read the current directory at startup",
                    )
                })?
                .into_owned(),
        },
        project_root: None,
    });
    let mut runtime = frame_state::SessionRuntime {
        #[cfg(feature = "ext")]
        extensions: Some(super::commands::guest::GuestCommands::new(
            config.extension_directories.clone(),
            environment.paths.extension_cache.clone(),
        )),
        registry: keymap.registry().clone(),
        command_effects: Default::default(),
        editor: external::editor::Controller::new(editor_provider),
        openers: Default::default(),
        navigation_defaults,
        navigation: nav,
        frontend: crate::frontend::active().map(frontend::Service::new),
        messages,
        file_monitor,
        quit_wait: Default::default(),
        pick_exit: None,
        result_file,
        selection_snapshot: None,
        frame: frame_state::FrameRuntime {
            optional_dirty: frame_state::BACKGROUND_NOTICES_DIRTY | frame_state::DISK_FAILURE_DIRTY,
            optional_deadline: None,
            command_history: super::command_history::CommandHistory::open(state_dir.clone()),
            interaction_dump: super::interaction_dump::Controller::new(state_dir),
            point_information: Default::default(),
            hover_title: Default::default(),
            selection: input_frame,
            input: frame_state::FrameInput {
                overlay,
                suspended_menu: None,
                xref_pending: None,
                keymap,
                last_admitted_command: None,
                snapshot_refresh_pending: false,
                which_key_due,
                which_key_visible,
                typeahead,
                deferred_event,
                interaction_timing,
                replay_after_present: None,
                window_wait: None,
                deferred_command,
                pending_cursor: None,
                pending_search_command: None,
                pending_search_commands: VecDeque::with_capacity(
                    super::input_orchestration::MAX_TYPEAHEAD,
                ),
                executing_search_command: None,
                cursor_publication: super::frame_present::CursorPublicationState::default(),
                current_cursor_publication: None,
                burst: input_burst,
                wheel_ramp,
                wheel_window,
                page_ramp,
                divider_drag: None,
                divider_hover: None,
                hover_window: None,
            },
            display: frame_state::FrameDisplay {
                styling_hold_since: None,
                initial_resource,
                surface: screen,
                requested: screen,
                minibuffer_extra: 0,
                minibuffer_applied: 0,
                leaves: Vec::with_capacity(4),
                dividers: Vec::with_capacity(2),
                layout_stack: Vec::with_capacity(8),
                others: Vec::with_capacity(2),
                accepted_parked: Vec::with_capacity(2),
                presented: mouse_layout,
                prefix_menu: which_key::Menu::default(),
                canvas: frame,
                presenter,
                last_frame,
                frame_rate: super::frame_rate::FrameRate::startup(
                    config.frame_rate,
                    screen.width,
                    fps,
                ),
                timer: frame_timer,
                redraw,
                ghost: false,
            },
            echo: frame_state::FrameEcho {
                #[cfg(test)]
                test_clock: Default::default(),
                last_path: last_echo_path,
                notice: echo_notice,
                pulse: echo_pulse,
                last_position_key,
                position_notice,
                last_position_phase,
                mtime_notice,
                last_mtime_phase,
                position: position_echo,
                position_label: String::with_capacity(24),
                mtime: mtime_echo,
                line: echo_line,
            },
        },
    };
    drop(session_construction);
    let _launcher_admission = crate::event_trace::stage("startup launcher admission");
    let pending_entries = if let Some(launch) = entry_launch.take() {
        let admission = if initial_zoxide_query.is_some() {
            launch
                .admit_seed(&mut runtime.navigation, runtime.frame.display.requested)
                .map(|()| None)
        } else {
            launch.admit_prefetched(
                &mut runtime.navigation,
                runtime.frame.display.requested,
                entry_prefetch,
            )
        };
        match admission {
            Ok(opening) => opening,
            Err(error) if pick.is_some() => return Err(io::Error::other(error)),
            Err(error) => {
                runtime.navigation.echo(error);
                None
            }
        }
    } else {
        None
    };
    if let Some(options) = pick {
        runtime.navigation.primary.pick_invocation =
            Some(pick_invocation::Invocation::new(options).with_zoxide_choice(zoxide_choice));
        pick_invocation::configure(&mut runtime.navigation);
    }
    if let Some(query) = initial_zoxide_query {
        super::open_zoxide_menu(&mut runtime, query, true, zoxide_choice);
    }
    Ok(Box::new(Initialized {
        runtime,
        frame_scratch: super::frame_present::FrameScratch::default(),
        winch,
        start_path,
        root_path,
        recent_files,
        pending_initial_source,
        pending_entries,
        frontend_uri,
        extras: DeferredExtras::new(extra_files),
    }))
}

#[cfg(test)]
#[path = "tests/bootstrap.rs"]
mod tests;
