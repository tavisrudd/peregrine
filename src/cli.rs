//! Command-line entry point: parses arguments, picks print, tree or
//! interactive mode, and hands the file to the renderer or the viewer.

use crate::document;
use crate::document::OrgCapabilities as _;
use crate::faces;
use crate::input_safety;
use crate::loading::LoadedText;
use crate::mode::ModeCapabilities as _;
use crate::org_scan::{Resolved, org_source_globs_in, resolve_input_path};
use crate::paths::display_home_path;
use crate::render::{
    DEFAULT_FILL_COLUMN, Decorations, FILL_COLUMN, install_worker_panic_hook, render,
};
use crate::tui;
use clap::builder::styling::{AnsiColor, Effects, Styles};
use clap::{FromArgMatches, Parser};
use std::io::{self, IsTerminal, Write};
use std::{
    env,
    ffi::OsString,
    path::{Path, PathBuf},
    process,
    time::Instant,
};

// Format the complete diagnostic before sanitizing, including nested errors.
// Unlike label sanitation, text sanitation retains diagnostic line breaks and tabs.
fn write_diagnostic(mut output: impl Write, message: std::fmt::Arguments<'_>) -> io::Result<()> {
    let message = pere_text::sanitize_text(std::borrow::Cow::Owned(message.to_string()));
    output.write_all(message.as_bytes())
}

macro_rules! diagnostic {
    ($($argument:tt)*) => {{
        let _ = write_diagnostic(
            io::stderr().lock(),
            format_args!("{}\n", format_args!($($argument)*)),
        );
    }};
}

fn exit_parse_error(error: clap::Error) -> ! {
    if error.use_stderr() {
        let _ = write_diagnostic(io::stderr().lock(), format_args!("{error}"));
    } else {
        // Help and version output keep Clap's stdout styling and layout.
        let _ = error.print();
    }
    process::exit(error.exit_code());
}

fn normalize_file_locations(
    files: &mut [PathBuf],
) -> Option<crate::navigation_target::PathLocation> {
    let mut first = None;
    for (index, file) in files.iter_mut().enumerate() {
        if let Some(location) = crate::navigation_target::path_location(file) {
            *file = location.path.clone();
            if index == 0 {
                first = Some(location);
            }
        }
    }
    first
}

fn initial_target(
    args: &Cli,
    location: Option<&crate::navigation_target::PathLocation>,
    to_stdout: bool,
) -> Result<Option<crate::navigation_target::InitialTarget>, String> {
    use crate::navigation_target::InitialTarget;
    Ok(args
        .jump
        .as_deref()
        .map(crate::navigation_target::parse_jump)
        .transpose()?
        .map(InitialTarget::Jump)
        .or_else(|| args.search.clone().map(InitialTarget::Search))
        .or_else(|| {
            (!to_stdout && !args.tree)
                .then_some(location)
                .flatten()
                .map(|location| InitialTarget::Source {
                    line: location.line,
                    column: location.column,
                })
        }))
}

/// The help and error colours, as cargo's: bold green headings, bold cyan
/// options and placeholders. clap's automatic colour choice writes them only
/// to a terminal and leaves them out when `NO_COLOR` is set.
const HELP_STYLES: Styles = Styles::styled()
    .header(
        AnsiColor::Green
            .on_default()
            .effects(Effects::BOLD.insert(Effects::UNDERLINE)),
    )
    .usage(
        AnsiColor::Green
            .on_default()
            .effects(Effects::BOLD.insert(Effects::UNDERLINE)),
    )
    .literal(AnsiColor::Cyan.on_default().effects(Effects::BOLD))
    .placeholder(AnsiColor::Cyan.on_default())
    .error(AnsiColor::Red.on_default().effects(Effects::BOLD))
    .valid(AnsiColor::Cyan.on_default())
    .invalid(AnsiColor::Yellow.on_default());

#[derive(Debug, Parser)]
#[command(
    name = "pere",
    styles = HELP_STYLES,
    about = "Read-only terminal viewer for Org, Markdown, and source files",
    before_help = "Commands:\n  pere FILE... Open files in the interactive viewer\n  pere peek TARGET [FILE] [OPTIONS] Narrow a document to a line, heading, anchor or Org ID\n  pere pick [DIR] [OPTIONS] Pick files, directories or locations\n  pere zoxide [OPTIONS] [QUERY...] Choose and print one directory\n  pere tmux-pick [OPTIONS] Pick paths in a tmux popup\n  pere fix-org-links [OPTIONS] [PATH...] Repair revision-pinned Org links",
    after_help = "Examples:\n  pere notes.org\n  pere peek id:org:example notes.org\n  pere pick --types file,directory\n  pere fix-org-links --dry-run\n\nUse pere peek --help, pere pick --help, pere zoxide --help, pere tmux-pick --help or pere fix-org-links --help for command options. Use ./peek, ./pick, ./zoxide, ./tmux-pick or ./fix-org-links to open literal files with those names."
)]
struct Cli {
    /// Org, Markdown, or source files to open; FILE:LINE[:COLUMN] starts at a source position in the viewer
    #[arg(value_name = "FILE")]
    files: Vec<PathBuf>,
    /// Write to stdout instead of opening the interactive explorer (the style defaults to pretty on a terminal)
    #[arg(long, help_heading = "Output", conflicts_with = "tui")]
    print: bool,
    /// Token-lean style, no colour; writes to stdout. The default without a terminal
    #[arg(long, visible_alias = "no-pretty", help_heading = "Output", conflicts_with_all = ["tui", "pretty"])]
    plain: bool,
    /// Decorated, coloured output, including through pipes; writes to stdout
    #[arg(long, help_heading = "Output", conflicts_with = "tui")]
    pretty: bool,
    /// Open the interactive explorer, even when stdout is not a terminal
    #[arg(long, help_heading = "Output", conflicts_with_all = ["print", "plain", "pretty", "bench"])]
    tui: bool,
    /// Start at a raw line, Org ID, <<anchor>>, or matching heading (use line:, id:, heading: to disambiguate)
    #[arg(long, value_name = "TARGET", help_heading = "Navigation", conflicts_with_all = ["search", "bench"])]
    jump: Option<String>,
    /// Open with incremental search active and this query entered; with a
    /// directory, enter it as the listing's query
    #[arg(long, value_name = "QUERY", help_heading = "Navigation", conflicts_with_all = ["jump", "print", "plain", "pretty", "bench"])]
    search: Option<String>,
    /// Print the heading or source-symbol tree and exit
    #[arg(long, help_heading = "Navigation", conflicts_with_all = ["tui", "search", "bench"])]
    tree: bool,
    /// Narrow to the jump target's heading; interactive or printable
    #[arg(
        long,
        requires = "jump",
        help_heading = "Navigation",
        conflicts_with = "bench"
    )]
    zoom: bool,
    /// Static preview width in terminal columns
    #[arg(long, value_name = "COLUMNS", help_heading = "Layout")]
    width: Option<usize>,
    /// Preferred paragraph width for Org and Markdown (capped at the viewport)
    #[arg(long, value_name = "COLUMNS", value_parser = parse_fill_column, help_heading = "Layout")]
    fill_column: Option<usize>,
    /// Directory that relative links resolve against for `-` (default: the current directory)
    #[arg(long, value_name = "DIR", help_heading = "Standard input")]
    cwd: Option<PathBuf>,
    /// Document type of `-`: a MIME type such as text/markdown or a short name such as md (default: text/x-org)
    #[arg(long, value_name = "TYPE", help_heading = "Standard input")]
    mime: Option<String>,
    /// Read standard input; the same as `-` as the FILE
    #[arg(long, help_heading = "Standard input")]
    stdin: bool,
    /// Name of the `-` buffer wherever `*stdin*` would show (default: *stdin*, or the base name of --as)
    #[arg(long, value_name = "NAME", help_heading = "Standard input")]
    name: Option<String>,
    /// Treat `-` as this file: its extension picks the type, its directory resolves links, its base name is the name
    #[arg(long = "as", value_name = "PATH", help_heading = "Standard input")]
    as_path: Option<PathBuf>,
    /// Frame-rate limit: none (default, alias no), auto (60 FPS at phone width), 30, 60 or 120
    #[arg(long, value_name = "none|auto|30|60|120", conflicts_with_all = ["print", "plain", "pretty", "tree", "bench"])]
    fps: Option<tui::FpsPolicy>,
    /// Maximum wait for a lone Escape before treating it as Esc (0–1000 ms)
    #[arg(long, value_name = "MS", value_parser = parse_escape_time, conflicts_with_all = ["print", "plain", "pretty", "tree", "bench"])]
    escape_time: Option<u64>,
    /// Version-1 sidecar identifying the original containing document of stdin
    #[arg(long, value_name = "PATH", help_heading = "Internal / developer")]
    source_context: Option<PathBuf>,
    /// Time N plain renders (default: 1000)
    #[arg(long, value_name = "N", num_args = 0..=1, default_missing_value = "1000", conflicts_with = "tui", help_heading = "Internal / developer")]
    bench: Option<usize>,
    /// Write the session's result (how it ended, its directory and the selections) to PATH at exit; implies --tui
    #[arg(long, value_name = "PATH", help_heading = "Session result", conflicts_with_all = ["print", "plain", "pretty", "tree", "bench", "frontend_fd"])]
    result_file: Option<PathBuf>,
    /// Encoding of the result file: nul (NUL-terminated, tab-separated records; the default) or jsonl
    #[arg(
        long,
        value_name = "nul|jsonl",
        requires = "result_file",
        help_heading = "Session result"
    )]
    result_format: Option<crate::session_result::Format>,
    /// Inherited duplex JSONL controller socket; terminal input remains separate
    #[arg(long, value_name = "FD", conflicts_with_all = ["tree", "bench", "stdin", "jump", "search", "zoom", "cwd", "mime", "name", "as_path", "source_context", "width", "fill_column"], help_heading = "Internal / developer")]
    frontend_fd: Option<i32>,
}

#[derive(Debug, Parser)]
#[command(name = "pere fix-org-links", bin_name = "pere fix-org-links", styles = HELP_STYLES,
    about = "Repair unambiguous revision-pinned Org links without changing Git history")]
struct FixOrgLinksCli {
    /// Report the same repairs without writing files
    #[arg(long)]
    dry_run: bool,
    /// Files or directories to inspect (default: all tracked Org files)
    paths: Vec<PathBuf>,
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum PickFormat {
    Text,
    Jsonl,
    Paths0,
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum PickType {
    File,
    Directory,
    Location,
}

#[derive(Debug, Parser)]
#[command(
    name = "pere pick",
    bin_name = "pere pick",
    styles = HELP_STYLES,
    about = "Pick files, directories or content-search locations; accepted results go to stdout",
    after_help = "The UI uses the controlling terminal, including when stdout is redirected; standard input is left unread. Tab toggles eligible selections. Enter descends a child directory or accepts the focused root directory; M-x picker-accept accepts explicitly. Escape cancels. Use ./pick or -- pick to view a literal file named pick."
)]
struct PickCli {
    /// Local directory to search (default: the current project or invocation directory)
    #[arg(value_name = "DIR")]
    directory: Option<PathBuf>,
    /// Initial directory query; content queries start with individual matching lines
    #[arg(long, value_name = "QUERY", default_value = "")]
    query: String,
    /// Start in the zoxide directory menu; --query filters its directory choices
    #[arg(long, conflicts_with = "resume")]
    zoxide: bool,
    /// Resume a file or physical source location from a shell completion token
    #[arg(long, value_name = "PATH[:LINE[:COLUMN]]")]
    resume: Option<PathBuf>,
    /// Accept only the focused result, without multi-selection
    #[arg(long)]
    single: bool,
    /// Output encoding; paths0 accepts files and directories
    #[arg(long, value_enum, default_value = "text")]
    format: PickFormat,
    /// Collectable result types, separated by commas (default: file,location,directory; paths0: file,directory)
    #[arg(long, value_enum, value_delimiter = ',', value_name = "TYPES")]
    types: Vec<PickType>,
    /// Inline terminal height as rows, a percentage, or auto
    #[arg(long, value_name = "HEIGHT")]
    height: Option<crate::tui::terminal_region::Height>,
    /// Frame-rate limit: none (default, alias no), auto (60 FPS at phone width), 30, 60 or 120
    #[arg(long, value_name = "none|auto|30|60|120")]
    fps: Option<tui::FpsPolicy>,
    /// Maximum wait for a lone Escape before treating it as Esc (0–1000 ms)
    #[arg(long, value_name = "MS", value_parser = parse_escape_time)]
    escape_time: Option<u64>,
    /// Root the initial listing at the invocation directory (`pere zoxide`).
    #[arg(skip)]
    root_at_invocation: bool,
    /// Enter in the zoxide menu accepts the directory (`pere zoxide`).
    #[arg(skip)]
    zoxide_accepts: bool,
}

#[derive(Debug, Parser)]
#[command(
    name = "pere zoxide",
    bin_name = "pere zoxide",
    styles = HELP_STYLES,
    about = "Choose one directory from zoxide's history or by path, and print it",
    after_help = "QUERY words seed the zoxide menu's filter. A query starting /, ~/, ./ or ../ lists that directory's subdirectories instead. Enter on a choice prints that directory; M-RET opens its listing instead, where Enter on a child enters it, C-l moves to the parent and Enter on the focused root prints it. Escape cancels with status 1. The same picker as pere pick --zoxide --single --types directory, rooted at the current directory, except that Enter prints at once. Use ./zoxide or -- zoxide to view a literal file named zoxide."
)]
struct ZoxideCli {
    /// Initial menu query; several words are joined with spaces
    #[arg(value_name = "QUERY")]
    query: Vec<String>,
    /// Output encoding
    #[arg(long, value_enum, default_value = "text")]
    format: PickFormat,
    /// Inline terminal height as rows, a percentage, or auto
    #[arg(long, value_name = "HEIGHT")]
    height: Option<crate::tui::terminal_region::Height>,
    /// Frame-rate limit: none (default, alias no), auto (60 FPS at phone width), 30, 60 or 120
    #[arg(long, value_name = "none|auto|30|60|120")]
    fps: Option<tui::FpsPolicy>,
    /// Maximum wait for a lone Escape before treating it as Esc (0–1000 ms)
    #[arg(long, value_name = "MS", value_parser = parse_escape_time)]
    escape_time: Option<u64>,
}

impl From<ZoxideCli> for PickCli {
    /// One directory through the standalone zoxide menu.
    fn from(zoxide: ZoxideCli) -> Self {
        Self {
            directory: None,
            query: zoxide.query.join(" "),
            zoxide: true,
            resume: None,
            single: true,
            format: zoxide.format,
            types: vec![PickType::Directory],
            height: zoxide.height,
            fps: zoxide.fps,
            escape_time: zoxide.escape_time,
            root_at_invocation: true,
            zoxide_accepts: true,
        }
    }
}

fn parse_escape_time(value: &str) -> Result<u64, String> {
    value
        .parse::<u64>()
        .ok()
        .filter(|value| *value <= 1000)
        .ok_or_else(|| "expected a whole number from 0 to 1000 milliseconds".to_owned())
}

/// `pere pick ...`, or `pere zoxide ...` as the pick it stands for.
fn parse_pick_invocation(arguments: &[OsString]) -> Result<Option<PickCli>, clap::Error> {
    let rest = || arguments[..1].iter().chain(arguments[2..].iter());
    match arguments.get(1) {
        Some(argument) if argument == "pick" => PickCli::try_parse_from(rest()).map(Some),
        Some(argument) if argument == "zoxide" => {
            ZoxideCli::try_parse_from(rest()).map(|zoxide| Some(zoxide.into()))
        }
        _ => Ok(None),
    }
}

impl PickCli {
    fn launch(
        &self,
        invocation_directory: &Path,
        catalog: &pere_core::mode::Catalog,
    ) -> io::Result<tui::entry_view::EntryLaunch> {
        let root = match &self.directory {
            None if self.root_at_invocation => {
                tui::entry_view::EntryRootStart::Explicit(invocation_directory.to_owned())
            }
            None => tui::entry_view::EntryRootStart::Project,
            Some(directory) => {
                if directory == Path::new("-") {
                    return Err(io::Error::other(
                        "pick needs a local directory; stdin is not a candidate source",
                    ));
                }
                // Keep raw path spelling: a symlink followed by .. must retain
                // its filesystem lookup meaning, rather than lexical normalization.
                let directory = if directory.is_absolute() {
                    directory.clone()
                } else {
                    invocation_directory.join(directory)
                };
                if !std::fs::metadata(&directory)?.is_dir() {
                    return Err(io::Error::other("pick needs a local directory"));
                }
                tui::entry_view::EntryRootStart::Explicit(directory)
            }
        };
        Ok(tui::entry_view::EntryLaunch {
            mode: catalog.launcher(),
            invocation_directory: invocation_directory.to_owned(),
            root,
            pick_startup: None,
            query: String::new(),
        })
    }

    fn choose(
        self,
        invocation_cwd: PathBuf,
        catalog: &std::sync::Arc<pere_core::mode::Catalog>,
        build: crate::BuildIdentity,
    ) -> io::Result<crate::pick::Outcome> {
        let launch = self.launch(&invocation_cwd, catalog)?;
        let format = match self.format {
            PickFormat::Text => crate::pick::Format::Text,
            PickFormat::Jsonl => crate::pick::Format::Jsonl,
            PickFormat::Paths0 => crate::pick::Format::Paths0,
        };
        let types = if self.types.is_empty() {
            format.default_types()
        } else {
            let mut types = crate::pick::Types::FILE;
            // Start from the first explicit value, so --types directory has no
            // implicit file eligibility.
            for (index, item) in self.types.iter().enumerate() {
                let value = match item {
                    PickType::File => crate::pick::Types::FILE,
                    PickType::Directory => crate::pick::Types::DIRECTORY,
                    PickType::Location => crate::pick::Types::LOCATION,
                };
                if index == 0 {
                    types = value;
                } else {
                    types.insert(value);
                }
            }
            types
        };
        if format == crate::pick::Format::Paths0 && types.contains(crate::pick::Types::LOCATION) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "paths0 cannot encode locations; exclude location from --types",
            ));
        }
        let options = crate::pick::Options {
            single: self.single,
            format,
            types,
            invocation_cwd: invocation_cwd.clone(),
            initial_query: self.query,
            resume: self.resume.map(|path| {
                if path.is_absolute() {
                    path
                } else {
                    invocation_cwd.join(path)
                }
            }),
        };
        tui::theme::load_user_faces(catalog);
        tui::run_pick(
            launch,
            options,
            self.height,
            self.fps,
            self.escape_time,
            self.zoxide.then_some(if self.zoxide_accepts {
                tui::ZoxideChoice::Accept
            } else {
                tui::ZoxideChoice::Continue
            }),
            catalog.clone(),
            build,
        )
    }

    fn run(
        self,
        catalog: &std::sync::Arc<pere_core::mode::Catalog>,
        build: crate::BuildIdentity,
    ) -> io::Result<i32> {
        match self.choose(crate::paths::require_working_directory()?, catalog, build)? {
            crate::pick::Outcome::Accepted(accepted) => {
                // run_pick has completed terminal cleanup and encoding preflight.
                let mut stdout = io::stdout().lock();
                stdout.write_all(&accepted.bytes)?;
                stdout.flush()?;
                Ok(0)
            }
            crate::pick::Outcome::Cancelled => Ok(1),
        }
    }
}

/// Normalize the target-first shorthand before the ordinary option parser.
/// Paths and option values remain native arguments; only argv[1] is reserved.
fn parse_invocation(
    arguments: impl IntoIterator<Item = OsString>,
    build: crate::BuildIdentity,
) -> Result<(Cli, bool), clap::Error> {
    let mut arguments: Vec<_> = arguments.into_iter().collect();
    let peek = arguments.get(1).is_some_and(|argument| argument == "peek");
    if !peek {
        let matches = matches_from(cli_command, build, arguments)?;
        return Cli::from_arg_matches(&matches).map(|args| (args, false));
    }
    arguments.remove(1);
    if arguments
        .get(1)
        .is_some_and(|target| target == "--help" || target == "-h")
    {
        return match matches_from(peek_command, build, arguments) {
            Ok(_) => unreachable!("peek help should exit from Clap"),
            Err(error) => Err(error),
        };
    }
    let Some(target) = arguments.get(1) else {
        return Err(peek_command(None).error(
            clap::error::ErrorKind::MissingRequiredArgument,
            "peek needs TARGET and optionally FILE: pere peek TARGET [FILE] [OPTIONS]",
        ));
    };
    if target.as_encoded_bytes().starts_with(b"-") {
        return Err(peek_command(None).error(
            clap::error::ErrorKind::InvalidValue,
            "peek needs TARGET before options: pere peek TARGET [FILE] [OPTIONS]",
        ));
    }
    arguments.insert(1, OsString::from("--jump"));
    let matches = matches_from(peek_command, build, arguments)?;
    let mut args = Cli::from_arg_matches(&matches)?;
    args.zoom = true;
    Ok((args, true))
}

/// Parse `arguments` with a `command` that names only the package version;
/// a version request parses again with the full identity of `build`, so only
/// `--version` reads an installed revision (`BuildIdentity::resolved`).
fn matches_from(
    command: fn(Option<crate::BuildIdentity>) -> clap::Command,
    build: crate::BuildIdentity,
    arguments: Vec<OsString>,
) -> Result<clap::ArgMatches, clap::Error> {
    match command(None).try_get_matches_from(&arguments) {
        Err(error) if error.kind() == clap::error::ErrorKind::DisplayVersion => {
            command(Some(build)).try_get_matches_from(arguments)
        }
        parsed => parsed,
    }
}

/// The viewer's command line, with `--version` naming the build `build`, or
/// only the package version without one.
fn cli_command(build: Option<crate::BuildIdentity>) -> clap::Command {
    use clap::CommandFactory;
    Cli::command().version(build.map_or_else(
        || env!("CARGO_PKG_VERSION").to_owned(),
        crate::BuildIdentity::version_text,
    ))
}

/// Peek shares viewer options, but presents the target-first invocation that
/// its admission parser accepts instead of the underlying --jump spelling.
fn peek_command(build: Option<crate::BuildIdentity>) -> clap::Command {
    cli_command(build)
        .bin_name("pere peek")
        .about("Narrow a document to a line, heading, anchor or Org ID")
        .override_usage("pere peek TARGET [FILE] [OPTIONS]")
        .before_help(None::<&str>)
        .after_help(
            "TARGET supplies --jump, and peek always enables --zoom. Only an Org ID may omit FILE. Lookup starts at the current Git root, or the current directory outside Git. Use ./peek or -- peek to open a literal file named peek.",
        )
}

/// Include cwd itself: project_root's ordinary callers pass a file path.
fn peek_search_root(directory: &Path) -> PathBuf {
    directory
        .ancestors()
        .find(|ancestor| ancestor.join(".git").exists())
        .unwrap_or(directory)
        .to_owned()
}

impl Cli {
    fn frontend_error(&self, peek: bool) -> Option<&'static str> {
        (self.frontend_fd.is_some() && (peek || self.files.len() != 1))
            .then_some("--frontend-fd requires exactly one initial URI and does not support peek")
    }
    /// Standard input names one buffer, whether selected by flag or by `-`.
    fn normalize_stdin(&mut self) -> Result<(), String> {
        if self.stdin {
            match self.files.as_slice() {
                [] => self.files.push(PathBuf::from("-")),
                [file] if file == Path::new("-") => {}
                _ => {
                    return Err(
                        "--stdin cannot be combined with a FILE (use one or the other)".to_owned(),
                    );
                }
            }
        }
        Ok(())
    }

    /// Finish shorthand input selection after the ordinary stdin normalization.
    fn peek_input(&mut self, directory: &Path) -> Result<(), String> {
        if self.files.len() > 1 {
            return Err("peek accepts one FILE: pere peek TARGET [FILE] [OPTIONS]".to_owned());
        }
        let target = crate::navigation_target::parse_jump(
            self.jump.as_deref().expect("peek supplies --jump"),
        )?;
        if self.files.is_empty() {
            if let Some(option) = self.stdin_only_option() {
                return Err(format!("{option} needs - or --stdin (standard input)"));
            }
            if !matches!(target, crate::navigation_target::JumpTarget::Id(_)) {
                return Err("peek needs FILE unless TARGET is an Org ID".to_owned());
            }
            self.files.push(peek_search_root(directory));
        }
        Ok(())
    }

    /// The first option given that only makes sense with standard input.
    fn stdin_only_option(&self) -> Option<&'static str> {
        [
            (self.cwd.is_some(), "--cwd"),
            (self.mime.is_some(), "--mime"),
            (self.name.is_some(), "--name"),
            (self.as_path.is_some(), "--as"),
            (self.source_context.is_some(), "--source-context"),
        ]
        .into_iter()
        .find_map(|(given, name)| given.then_some(name))
    }

    /// Multiple files are an interactive request; stdin still names one buffer.
    fn multiple_files_error(&self) -> Result<(), String> {
        if self.files.len() <= 1 {
            return Ok(());
        }
        if self.files.iter().any(|path| path == Path::new("-")) {
            return Err("standard input cannot be combined with other FILE arguments".to_owned());
        }
        if self.print || self.plain || self.pretty || self.tree || self.bench.is_some() {
            return Err("multiple FILE arguments need the interactive viewer".to_owned());
        }
        Ok(())
    }

    /// Why a directory argument cannot open the directory launcher: a
    /// flag that asks for output or a position in a document, or no terminal
    /// to show the picker on (the default without one is plain output, which a
    /// directory cannot give).
    fn directory_picker_error(&self, terminal: bool) -> Result<(), String> {
        let flag = [
            (self.print, "--print"),
            (self.plain, "--plain"),
            (self.pretty, "--pretty"),
            (self.tree, "--tree"),
            (self.zoom, "--zoom"),
            (self.jump.is_some(), "--jump"),
            (self.bench.is_some(), "--bench"),
        ]
        .into_iter()
        .find_map(|(given, name)| given.then_some(name));
        if let Some(flag) = flag {
            return Err(format!(
                "a directory opens directory search and cannot be used with {flag} \
                 (only --jump id:ORG-ID takes a directory)"
            ));
        }
        if !terminal {
            return Err("a directory opens directory search and needs a terminal".to_owned());
        }
        Ok(())
    }
}

/// The output flags and what the environment says about stdout.
#[derive(Clone, Copy)]
struct OutputChoice {
    print: bool,
    plain: bool,
    pretty: bool,
    /// Standard output is a terminal.
    terminal: bool,
    /// `CLICOLOR_FORCE` is set to anything but `0`.
    color_forced: bool,
}

/// Where static output goes and how it looks.
#[derive(Debug, Eq, PartialEq)]
struct OutputStyle {
    /// Write to stdout instead of opening the viewer.
    to_stdout: bool,
    decorations: Decorations,
    color: bool,
}

/// The one decision of destination and style. `--print`, `--plain` and
/// `--pretty` all mean stdout, and so does stdout not being a terminal. The
/// style is `--plain` (`--no-pretty`) or `--pretty` when given; otherwise
/// pretty on a terminal and plain without one. Explicit `--pretty` forces
/// colour through pipes; implicit pretty style follows the terminal or
/// `CLICOLOR_FORCE` decision.
fn output_style(choice: OutputChoice) -> OutputStyle {
    let pretty = if choice.plain {
        false
    } else {
        choice.pretty || choice.terminal
    };
    OutputStyle {
        to_stdout: choice.print || choice.plain || choice.pretty || !choice.terminal,
        decorations: if pretty {
            Decorations::Terminal
        } else {
            Decorations::Plain
        },
        color: pretty && (choice.pretty || choice.terminal || choice.color_forced),
    }
}

fn color_forced() -> bool {
    env::var_os("CLICOLOR_FORCE").is_some_and(|value| !value.is_empty() && value != "0")
}

fn parse_fill_column(value: &str) -> Result<usize, String> {
    let column = value.parse::<usize>().map_err(|error| error.to_string())?;
    (column >= 20)
        .then_some(column)
        .ok_or_else(|| "fill column must be at least 20".to_owned())
}

/// What the options that only make sense with standard input say about it.
struct StdinOptions<'a> {
    cwd: Option<&'a Path>,
    mime: Option<&'a str>,
    name: Option<&'a str>,
    as_path: Option<&'a Path>,
    source_context: Option<&'a Path>,
}

/// Read standard input as a buffer with no file. `--as PATH` makes it stand
/// for that file: the mode its name gets, the directory links resolve
/// against and the buffer's name; `--cwd`, `--mime` and `--name` override
/// each. The virtual path is always `*stdin*` with the mode's extension in
/// that directory, never PATH itself, so a read of the real file (a link to
/// it) still reaches the disk. Org without any of them.
fn read_stdin_buffer(
    catalog: &pere_core::mode::Catalog,
    options: &StdinOptions,
) -> Result<Resolved, String> {
    let (as_directory, as_name, as_mode) = match options.as_path {
        Some(as_path) => {
            let absolute = crate::paths::absolute_path(as_path)
                .map_err(|error| format!("--as {}: {error}", display_home_path(as_path)))?;
            let name = absolute
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .ok_or_else(|| format!("--as {}: no file name", display_home_path(as_path)))?;
            let directory = absolute.parent().map(Path::to_path_buf);
            (directory, Some(name), Some(catalog.mode_for(&absolute)))
        }
        None => (None, None, None),
    };
    let directory = match (options.cwd, as_directory) {
        (Some(directory), _) => crate::paths::absolute_path(directory)
            .map_err(|error| format!("{}: {error}", display_home_path(directory)))?,
        (None, Some(directory)) => directory,
        (None, None) => crate::paths::require_working_directory()
            .map_err(|error| format!("could not read current directory: {error}"))?,
    };
    if !directory.is_dir() {
        return Err(format!(
            "{}: not a directory (from {})",
            display_home_path(&directory),
            if options.cwd.is_some() {
                "--cwd"
            } else {
                "--as"
            }
        ));
    }
    let mode = match (options.mime, as_mode) {
        (Some(mime), _) => catalog
            .mode_for_type(mime)
            .map_err(|error| error.to_string())?,
        (None, Some(mode)) => mode,
        (None, None) => catalog
            .mode_for_type(DEFAULT_MIME)
            .map_err(|error| error.to_string())?,
    };
    let path = catalog.stdin_path(&directory, mode);
    let bytes = input_safety::read_text(io::stdin().lock())
        .map_err(|error| format!("standard input: {error}"))?;
    let mut buffer = crate::paths::StdinBuffer::new(path.clone(), bytes);
    if let Some(name) = options.name.map(str::to_owned).or(as_name) {
        buffer.name = name;
    }
    if let Some(sidecar) = options.source_context {
        let sidecar = sidecar.to_owned();
        buffer.context = Some(
            crate::worker::WorkerJob::spawn("Producer context", move |permit| {
                crate::producer::load(permit, &sidecar)
            })
            .wait_result()?,
        );
    }
    crate::paths::install_stdin_buffer(buffer);
    Ok(Resolved {
        path,
        duplicate: None,
    })
}

/// The document type of standard input when `--mime` is absent.
const DEFAULT_MIME: &str = "text/x-org";

pub(crate) fn run(build: crate::BuildIdentity, catalog: pere_core::mode::Catalog) {
    run_arguments(env::args_os().collect(), build, catalog);
}

fn run_arguments(
    arguments: Vec<std::ffi::OsString>,
    build: crate::BuildIdentity,
    catalog: pere_core::mode::Catalog,
) {
    tui::capture_startup_environment();
    install_worker_panic_hook();
    // The application's catalog of its ordered mode packages, as the binary
    // passed it. Runtimes prepared here and the session share this snapshot.
    let catalog = std::sync::Arc::new(catalog);
    if arguments
        .get(1)
        .is_some_and(|argument| argument == "tmux-pick")
    {
        let args = crate::tmux_pick::Args::try_parse_from(
            arguments[..1].iter().chain(arguments[2..].iter()),
        )
        .unwrap_or_else(|error| exit_parse_error(error));
        let status = crate::tmux_pick::run(args).unwrap_or_else(|error| {
            diagnostic!("pere tmux: {error}");
            2
        });
        process::exit(status);
    }
    if arguments
        .get(1)
        .is_some_and(|argument| argument == "fix-org-links")
    {
        let args =
            FixOrgLinksCli::try_parse_from(arguments[..1].iter().chain(arguments[2..].iter()))
                .unwrap_or_else(|error| exit_parse_error(error));
        let globs = org_source_globs_in(&catalog);
        let status =
            crate::fix_org_links::run(args.paths, globs, args.dry_run, |source, path, search| {
                crate::target_selection::org_file_search_target(source, path, search)
                    .map(|_| ())
                    .map_err(|error| error.to_string())
            })
            .unwrap_or_else(|error| {
                diagnostic!("pere: {error}");
                2
            });
        process::exit(status);
    }
    if let Some(pick) =
        parse_pick_invocation(&arguments).unwrap_or_else(|error| exit_parse_error(error))
    {
        let status = pick.run(&catalog, build).unwrap_or_else(|error| {
            diagnostic!("pere: {error}");
            2
        });
        process::exit(status);
    }
    let (mut args, peek) =
        parse_invocation(arguments, build).unwrap_or_else(|error| exit_parse_error(error));
    if let Err(error) = args.normalize_stdin() {
        diagnostic!("pere: {error}");
        process::exit(2);
    }
    // A result file implies the viewer, on the controlling terminal; the
    // path is checked and truncated before the UI opens.
    let mut result_file = args.result_file.take().map(|path| {
        args.tui = true;
        crate::session_result::ResultFile::open(path, args.result_format.unwrap_or_default())
            .unwrap_or_else(|error| {
                diagnostic!("pere: {error}");
                process::exit(2);
            })
    });
    let mut print_frontend = None;
    if let Some(fd) = args.frontend_fd {
        if args.frontend_error(peek).is_some() {
            diagnostic!(
                "pere: --frontend-fd needs an initial URI; printing needs exactly one and peek is unsupported"
            );
            process::exit(2);
        }
        let printing = !args.tui
            && (args.print
                || args.plain
                || args.pretty
                || args.tree
                || !io::stdout().is_terminal());
        if printing {
            print_frontend = Some(
                crate::frontend::connect_for_print(fd).unwrap_or_else(|error| {
                    diagnostic!("pere: {error}");
                    process::exit(1);
                }),
            );
        } else {
            let result = crate::frontend::connect(fd).and_then(|_connection| {
                let uri = args
                    .files
                    .first()
                    .and_then(|path| path.to_str())
                    .ok_or_else(|| {
                        io::Error::other("--frontend-fd needs an initial resource URI")
                    })?;
                tui::theme::load_user_faces(&catalog);
                tui::run_frontend(
                    uri.to_owned(),
                    args.fps,
                    args.escape_time,
                    catalog.clone(),
                    build,
                )
            });
            if let Err(error) = result {
                diagnostic!("pere: {error}");
                process::exit(1);
            }
            return;
        }
    }
    if peek {
        let directory = if args.files.is_empty() {
            crate::paths::require_working_directory().unwrap_or_else(|error| {
                diagnostic!("pere: could not read current directory: {error}");
                process::exit(2);
            })
        } else {
            PathBuf::from(".")
        };
        if let Err(error) = args.peek_input(&directory) {
            diagnostic!("pere: {error}");
            process::exit(2);
        }
    }
    // Faces resolve once, before anything renders.
    tui::theme::load_user_faces(&catalog);
    let _ = FILL_COLUMN.set(
        args.fill_column
            .or(tui::config::startup().fill_column)
            .unwrap_or(DEFAULT_FILL_COLUMN),
    );
    if let Err(error) = args.multiple_files_error() {
        diagnostic!("pere: {error}");
        process::exit(2);
    }
    let Some(_) = args.files.first() else {
        if let Some(option) = args.stdin_only_option() {
            diagnostic!("pere: {option} needs - or --stdin (standard input)");
            process::exit(2);
        }
        if args.print
            || args.plain
            || args.pretty
            || args.tree
            || args.jump.is_some()
            || args.search.is_some()
            || args.zoom
            || args.bench.is_some()
        {
            diagnostic!("pere: this option needs a FILE");
            process::exit(2);
        }
        let directory = crate::paths::require_working_directory().unwrap_or_else(|error| {
            diagnostic!("pere: could not read current directory: {error}");
            process::exit(1);
        });
        if let Err(error) = tui::run_directory_launcher(
            tui::entry_view::EntryLaunch {
                mode: catalog.launcher(),
                invocation_directory: directory,
                root: tui::entry_view::EntryRootStart::Project,
                pick_startup: None,
                query: String::new(),
            },
            args.fps,
            args.escape_time,
            result_file.take(),
            catalog.clone(),
            build,
        ) {
            diagnostic!("pere: {error}");
            process::exit(1);
        }
        return;
    };
    // Resolve every file argument before directory and mode routing. Only the
    // first file supplies the initial window's position.
    let first_location = normalize_file_locations(&mut args.files);
    let input_file = &args.files[0];
    if input_file != Path::new("-") && args.stdin_only_option().is_none() {
        let directory = crate::paths::absolute_from_working_directory(input_file);
        let id_lookup = matches!(
            args.jump
                .as_deref()
                .map(crate::navigation_target::parse_jump),
            Some(Ok(crate::navigation_target::JumpTarget::Id(_)))
        );
        if directory.is_dir() && args.files.len() > 1 {
            diagnostic!("pere: multiple FILE arguments cannot start with a directory");
            process::exit(2);
        }
        if directory.is_dir() && !id_lookup {
            // A result file opens the launcher on the controlling terminal.
            let terminal = io::stdout().is_terminal() || result_file.is_some();
            if let Err(message) = args.directory_picker_error(terminal) {
                diagnostic!("pere: {message}");
                process::exit(2);
            }
            let invocation_directory =
                crate::paths::require_working_directory().unwrap_or_else(|error| {
                    diagnostic!("pere: could not read current directory: {error}");
                    process::exit(1);
                });
            if let Err(error) = tui::run_directory_launcher(
                tui::entry_view::EntryLaunch {
                    mode: catalog.launcher(),
                    invocation_directory,
                    root: tui::entry_view::EntryRootStart::Explicit(directory),
                    pick_startup: None,
                    query: args.search.clone().unwrap_or_default(),
                },
                args.fps,
                args.escape_time,
                result_file.take(),
                catalog.clone(),
                build,
            ) {
                diagnostic!("pere: {error}");
                process::exit(1);
            }
            return;
        }
    }
    let width = args
        .width
        .or_else(|| {
            env::var("FZF_PREVIEW_COLUMNS")
                .ok()
                .and_then(|value| value.parse::<usize>().ok())
                .map(|columns| columns.saturating_sub(4))
        })
        .unwrap_or(76)
        .max(12);
    let style = output_style(OutputChoice {
        print: args.print,
        plain: args.plain,
        pretty: args.pretty,
        // A result file's session draws on the controlling terminal.
        terminal: io::stdout().is_terminal() || result_file.is_some(),
        color_forced: color_forced(),
    });
    let initial_target = initial_target(&args, first_location.as_ref(), style.to_stdout)
        .unwrap_or_else(|error| {
            diagnostic!("pere: {error}");
            process::exit(2);
        });
    if args.jump.is_some() && style.to_stdout && !args.zoom && !args.tree {
        diagnostic!("pere: --jump with --print/--plain/--pretty needs --zoom or --tree");
        process::exit(2);
    }
    let print_view = args.tree || args.zoom && style.to_stdout;
    let interactive = !print_view
        && (args.tui || initial_target.is_some() || (!style.to_stdout && args.bench.is_none()));
    if args.files.len() > 1 && !interactive {
        diagnostic!("pere: multiple FILE arguments need the interactive viewer");
        process::exit(2);
    }
    // The viewer shows the faces file's problems in *log*; output without
    // it prints them.
    if !interactive {
        for problem in tui::theme::take_problems() {
            diagnostic!("pere: {problem}");
        }
    }
    let initial_catalog = catalog;
    let resolved = if input_file == Path::new("-") {
        read_stdin_buffer(
            &initial_catalog,
            &StdinOptions {
                cwd: args.cwd.as_deref(),
                mime: args.mime.as_deref(),
                name: args.name.as_deref(),
                as_path: args.as_path.as_deref(),
                source_context: args.source_context.as_deref(),
            },
        )
        .unwrap_or_else(|error| {
            diagnostic!("pere: {error}");
            process::exit(2);
        })
    } else if print_frontend.is_some() {
        Resolved {
            path: crate::frontend::virtual_path(input_file.to_str().unwrap_or_default())
                .unwrap_or_else(|error| {
                    diagnostic!("pere: {error}");
                    process::exit(2);
                }),
            duplicate: None,
        }
    } else if let Some(option) = args.stdin_only_option() {
        diagnostic!("pere: {option} needs - or --stdin (standard input)");
        process::exit(2);
    } else {
        resolve_input_path(input_file, initial_target.as_ref(), &initial_catalog).unwrap_or_else(
            |error| {
                diagnostic!("pere: {error}");
                process::exit(2);
            },
        )
    };
    if interactive && input_file == Path::new("-") {
        // Standard input was the document; keys come from the terminal.
        if let Err(error) = tui::take_terminal_input() {
            diagnostic!("pere: {error}");
            process::exit(1);
        }
    }
    let file = resolved.path;
    // Full-usage diagnostics carry the existing recorder and request through
    // the initial worker. Ordinary launches retain their usual installation order.
    let startup_full_usage =
        (interactive && io::stdin().is_terminal() && io::stdout().is_terminal())
            .then(tui::full_usage_requested);
    let early_startup = if let Some(full_usage) = startup_full_usage {
        tui::EarlyStartup::start_if_requested(full_usage, initial_target.as_ref(), args.zoom, build)
            .unwrap_or_else(|error| {
                diagnostic!("pere: {error}");
                process::exit(1)
            })
    } else {
        None
    };
    let load_path = file.clone();
    let preferred = crate::paths::is_stdin_buffer(&file).then(|| initial_catalog.mode_for(&file));
    let load = {
        let _context = early_startup.as_ref().map(tui::EarlyStartup::enter);
        let catalog = initial_catalog.clone();
        crate::worker::WorkerJob::spawn("Initial resource", move |permit| {
            let _stage = crate::event_trace::startup_stage("initial resource load");
            crate::loading::load(
                &catalog,
                &load_path,
                None,
                preferred,
                width,
                Some(permit),
                |path, _, loaded_mode, width| {
                    if let Some(loaded) = loaded_mode.load_special(path, width) {
                        loaded
                    } else {
                        input_safety::read_text_bytes(path).map(|plain| LoadedText {
                            plain,
                            styled: None,
                        })
                    }
                },
            )
            .map_err(|error| error.to_string())
        })
    };
    let envelope = load.wait_result().unwrap_or_else(|error| {
        diagnostic!("{}: {error}", display_home_path(&file));
        process::exit(1);
    });
    let mode = envelope.mode;
    // The document viewer shows the warning itself, where stderr would stay
    // hidden under it; every other path prints it.
    let mut duplicate = resolved.duplicate;
    if !(interactive && mode.document().is_some())
        && let Some(duplicate) = duplicate.take()
    {
        diagnostic!("pere: {}", duplicate.details);
    }
    if mode.document().is_none() {
        if interactive {
            if let Err(error) = tui::run_source(
                &file,
                envelope,
                initial_target,
                args.zoom,
                tui::FileStartup {
                    duplicate: None,
                    extra_files: &args.files[1..],
                    fps: args.fps,
                    escape_time: args.escape_time,
                    early: early_startup,
                    full_usage: startup_full_usage,
                    catalog: &initial_catalog,
                    build,
                    result_file: result_file.take(),
                },
            ) {
                diagnostic!("pere: {error}");
                process::exit(1);
            }
            return;
        }
        let resource = envelope.resource;
        let file = envelope.path;
        let runtime = envelope.mode.create_runtime(&file, &initial_catalog);
        let diagnostics = runtime
            .prepare_literal(&resource, document::Escapes::Dropped)
            .unwrap_or_else(|error| {
                diagnostic!("{}: {error}", display_home_path(&file));
                process::exit(1)
            });
        for diagnostic in diagnostics.iter() {
            diagnostic!("pere: {diagnostic}");
        }
        let mut bytes = resource.bytes.to_vec();
        pere_text::sanitize_bytes(&mut bytes);
        let colours = faces::syntax_colours();
        let print_pretty = |text: Vec<u8>| {
            if let (true, Some(colour)) = (style.color, envelope.mode.highlight().tree_sitter()) {
                let mode = envelope.mode;
                // A slow output consumer must not impose a deadline on this job.
                let job =
                    crate::worker::WorkerJob::spawn_service_waking("Print source", move |permit| {
                        use std::io::Write;
                        let stdout = io::stdout();
                        let mut output = io::BufWriter::new(stdout.lock());
                        let result = tui::visit_tree_rows(
                            &text,
                            mode,
                            colour,
                            colours,
                            permit,
                            |row, ending| {
                                output.write_all(row.as_bytes())?;
                                output.write_all(ending)
                            },
                        );
                        Ok(result.and_then(|()| output.flush()))
                    });
                return job.wait_result().map_err(io::Error::other)?;
            }
            crate::headless::print_source_pretty(
                &text,
                &file,
                style.color,
                envelope.mode.highlight().syntax(),
                colours.theme.map(|theme| theme.name()),
            )
        };
        if args.tree || args.zoom && style.to_stdout {
            let jump = match &initial_target {
                Some(crate::navigation_target::InitialTarget::Jump(jump)) => Some(jump),
                Some(
                    crate::navigation_target::InitialTarget::Search(_)
                    | crate::navigation_target::InitialTarget::Source { .. },
                )
                | None => None,
            };
            let output = crate::headless::print_source_outline(
                envelope.mode,
                &bytes,
                jump,
                args.tree,
                args.zoom,
            )
            .unwrap_or_else(|error| {
                diagnostic!("pere: {error}");
                process::exit(2)
            });
            let result = if !args.tree && style.color {
                print_pretty(output)
            } else {
                io::stdout().write_all(&output)
            };
            if let Err(error) = result
                && error.kind() != io::ErrorKind::BrokenPipe
            {
                diagnostic!("pere: {error}");
                process::exit(1);
            }
        } else if style.decorations == Decorations::Plain || args.print && !args.pretty {
            if let Err(error) = io::stdout().write_all(&bytes)
                && error.kind() != io::ErrorKind::BrokenPipe
            {
                diagnostic!("pere: {error}");
                process::exit(1);
            }
        } else {
            if let Err(error) = print_pretty(bytes) {
                diagnostic!("pere: {error}");
                process::exit(1);
            }
        }
        if !diagnostics.is_empty() {
            process::exit(1);
        }
        return;
    }
    // Plain output prints a Markdown escape as typed; the rest drops its backslash.
    let escapes = if style.decorations == Decorations::Plain {
        document::Escapes::Typed
    } else {
        document::Escapes::Dropped
    };
    let prepare_structure = interactive || args.tree;
    let source_coordinates = match &initial_target {
        Some(crate::navigation_target::InitialTarget::Source { line, column }) => {
            Some((*line, *column))
        }
        _ => None,
    };
    let full_usage = early_startup
        .as_ref()
        .is_some_and(tui::EarlyStartup::full_usage);
    let preparation = {
        let _context = early_startup.as_ref().map(tui::EarlyStartup::enter);
        let catalog = initial_catalog.clone();
        crate::worker::WorkerJob::spawn("Initial document", move |permit| {
            let _stage = tui::document_preparation_stage(full_usage);
            let prepared = document::OutlineDocument::prepare_resource_with_structure(
                envelope.mode,
                envelope.resource,
                &envelope.path,
                escapes,
                prepare_structure,
                &catalog,
            )?;
            let source_location = source_coordinates
                .map(|(line, column)| {
                    crate::navigation_target::ResolvedSource::in_document(
                        &prepared,
                        &envelope.path,
                        line,
                        column,
                        permit,
                    )?
                    .ok_or_else(|| "source position is outside the loaded text".to_owned())
                })
                .transpose()?;
            Ok((envelope.path, prepared, source_location))
        })
    };
    let prepared = preparation.wait_result().unwrap_or_else(|error| {
        diagnostic!("{}: {error}", display_home_path(&file));
        process::exit(1);
    });
    let (file, source, source_location) = prepared;
    let preparation_failed = !source.diagnostics().is_empty();
    if !interactive {
        for diagnostic in source.diagnostics() {
            diagnostic!("pere: {diagnostic}");
        }
    }
    if print_view {
        // The tree is plain unless `--pretty` asks for the decorated one.
        let tree_decorations = if args.pretty {
            style.decorations
        } else {
            Decorations::Plain
        };
        let color = style.color && args.pretty;
        let result = if args.tree {
            // Clap rejects --tree with --search, so the target is a jump.
            let jump = match initial_target {
                Some(crate::navigation_target::InitialTarget::Jump(jump)) => Some(jump),
                Some(
                    crate::navigation_target::InitialTarget::Search(_)
                    | crate::navigation_target::InitialTarget::Source { .. },
                )
                | None => None,
            };
            crate::headless::print_tree(
                &source,
                width,
                jump,
                args.zoom,
                color,
                tree_decorations,
                Some(faces::OUTLINE_ID.ansi),
            )
        } else {
            crate::headless::print_zoomed_contents(
                &source,
                width,
                initial_target,
                color,
                style.decorations,
            )
        };
        match result {
            Ok(tree) => {
                if let Err(error) = io::stdout().write_all(tree.as_bytes())
                    && error.kind() != io::ErrorKind::BrokenPipe
                {
                    diagnostic!("failed to write tree: {error}");
                    process::exit(1);
                }
            }
            Err(error) => {
                diagnostic!("pere: {error}");
                process::exit(2);
            }
        }
    } else if interactive {
        if let Err(error) = tui::run(
            &source,
            &file,
            initial_target,
            source_location,
            args.zoom,
            tui::FileStartup {
                duplicate: duplicate.as_ref(),
                extra_files: &args.files[1..],
                fps: args.fps,
                escape_time: args.escape_time,
                early: early_startup,
                full_usage: startup_full_usage,
                catalog: &initial_catalog,
                build,
                result_file: result_file.take(),
            },
        ) {
            // The viewer never showed the warning, so it goes to stderr.
            if let Some(duplicate) = &duplicate {
                diagnostic!("pere: {}", duplicate.details);
            }
            diagnostic!("pere: {error}");
            process::exit(1);
        }
    } else if let Some(bench) = args.bench {
        let start = Instant::now();
        for _ in 0..bench {
            let _ = render(&source, width, false);
        }
        diagnostic!(
            "{} renders in {:.3} ms",
            bench,
            start.elapsed().as_secs_f64() * 1000.0
        );
    } else if let Err(error) = io::stdout().write_all(
        mode.render_preview(&source, width, style.color, style.decorations)
            .as_bytes(),
    ) && error.kind() != io::ErrorKind::BrokenPipe
    {
        diagnostic!("failed to write preview: {error}");
        process::exit(1);
    }
    if !interactive && preparation_failed {
        process::exit(1);
    }
}

#[cfg(test)]
mod tests;
