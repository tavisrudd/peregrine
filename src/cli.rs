//! Command-line entry point: parses arguments, picks print, tree or
//! interactive mode, and hands the file to the renderer or the viewer.

use crate::document;
use crate::input_safety;
use crate::mode;
use crate::paths::{display_home_path, resolve_input_path, Resolved};
use crate::render::{install_worker_panic_hook, render, Decorations, FillColumns, FILL_COLUMNS};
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
    let message = ov_text::sanitize_text(std::borrow::Cow::Owned(message.to_string()));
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
    name = "org-view",
    version,
    styles = HELP_STYLES,
    about = "Read-only terminal viewer for Org, Markdown, and source files",
    before_help = "Commands:\n  ov FILE... Open files in the interactive viewer\n  ov peek TARGET [FILE] [OPTIONS] Narrow a document to a line, heading, anchor or Org ID\n  ov pick [DIR] [OPTIONS] Pick files, directories or locations\n  ov tmux-pick [OPTIONS] Pick paths in a tmux popup\n  ov fix-org-links [OPTIONS] [PATH...] Repair revision-pinned Org links",
    after_help = "Examples:\n  ov notes.org\n  ov peek id:org:example notes.org\n  ov pick --types file,directory\n  ov fix-org-links --dry-run\n\nUse ov peek --help, ov pick --help, ov tmux-pick --help or ov fix-org-links --help for command options. Use ./peek, ./pick, ./tmux-pick or ./fix-org-links to open literal files with those names."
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
    /// Open with incremental search active and this query entered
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
    /// Org paragraph width, overriding --fill-column
    #[arg(long, value_name = "COLUMNS", value_parser = parse_fill_column, help_heading = "Layout")]
    org_fill_column: Option<usize>,
    /// Markdown paragraph width, overriding --fill-column
    #[arg(long, value_name = "COLUMNS", value_parser = parse_fill_column, help_heading = "Layout")]
    markdown_fill_column: Option<usize>,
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
    /// Inherited duplex JSONL controller socket; terminal input remains separate
    #[arg(long, value_name = "FD", conflicts_with_all = ["tree", "bench", "stdin", "jump", "search", "zoom", "cwd", "mime", "name", "as_path", "source_context", "width", "fill_column", "org_fill_column", "markdown_fill_column"], help_heading = "Internal / developer")]
    frontend_fd: Option<i32>,
}

#[derive(Debug, Parser)]
#[command(name = "ov fix-org-links", bin_name = "ov fix-org-links", styles = HELP_STYLES,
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
    name = "ov pick",
    bin_name = "ov pick",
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
}

fn parse_escape_time(value: &str) -> Result<u64, String> {
    value
        .parse::<u64>()
        .ok()
        .filter(|value| *value <= 1000)
        .ok_or_else(|| "expected a whole number from 0 to 1000 milliseconds".to_owned())
}

fn parse_pick_invocation(arguments: &[OsString]) -> Result<Option<PickCli>, clap::Error> {
    if !arguments.get(1).is_some_and(|argument| argument == "pick") {
        return Ok(None);
    }
    PickCli::try_parse_from(arguments[..1].iter().chain(arguments[2..].iter())).map(Some)
}

impl PickCli {
    fn launch(&self, invocation_directory: &Path) -> io::Result<tui::entry_view::EntryLaunch> {
        let root = match &self.directory {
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
            mode: crate::mode::launcher_mode(),
            invocation_directory: invocation_directory.to_owned(),
            root,
            pick_startup: None,
        })
    }

    fn choose(self, invocation_cwd: PathBuf) -> io::Result<crate::pick::Outcome> {
        let launch = self.launch(&invocation_cwd)?;
        let types = if self.types.is_empty() {
            if matches!(self.format, PickFormat::Paths0) {
                crate::pick::Types::PATHS
            } else {
                crate::pick::Types::DEFAULT
            }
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
        if matches!(self.format, PickFormat::Paths0) && types.contains(crate::pick::Types::LOCATION)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "paths0 cannot encode locations; exclude location from --types",
            ));
        }
        let options = crate::pick::Options {
            single: self.single,
            format: match self.format {
                PickFormat::Text => crate::pick::Format::Text,
                PickFormat::Jsonl => crate::pick::Format::Jsonl,
                PickFormat::Paths0 => crate::pick::Format::Paths0,
            },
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
        tui::faces::load_user_faces();
        tui::run_pick(
            launch,
            options,
            self.height,
            self.fps,
            self.escape_time,
            self.zoxide,
        )
    }

    fn run(self) -> io::Result<i32> {
        match self.choose(env::current_dir()?)? {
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
) -> Result<(Cli, bool), clap::Error> {
    let mut arguments: Vec<_> = arguments.into_iter().collect();
    let peek = arguments.get(1).is_some_and(|argument| argument == "peek");
    if !peek {
        return Cli::try_parse_from(arguments).map(|args| (args, false));
    }
    arguments.remove(1);
    if arguments
        .get(1)
        .is_some_and(|target| target == "--help" || target == "-h")
    {
        return match peek_command().try_get_matches_from(arguments) {
            Ok(_) => unreachable!("peek help should exit from Clap"),
            Err(error) => Err(error),
        };
    }
    let Some(target) = arguments.get(1) else {
        return Err(peek_command().error(
            clap::error::ErrorKind::MissingRequiredArgument,
            "peek needs TARGET and optionally FILE: ov peek TARGET [FILE] [OPTIONS]",
        ));
    };
    if target.as_encoded_bytes().starts_with(b"-") {
        return Err(peek_command().error(
            clap::error::ErrorKind::InvalidValue,
            "peek needs TARGET before options: ov peek TARGET [FILE] [OPTIONS]",
        ));
    }
    arguments.insert(1, OsString::from("--jump"));
    let matches = peek_command().try_get_matches_from(arguments)?;
    let mut args = Cli::from_arg_matches(&matches)?;
    args.zoom = true;
    Ok((args, true))
}

/// Peek shares viewer options, but presents the target-first invocation that
/// its admission parser accepts instead of the underlying --jump spelling.
fn peek_command() -> clap::Command {
    use clap::CommandFactory;
    Cli::command()
        .bin_name("ov peek")
        .about("Narrow a document to a line, heading, anchor or Org ID")
        .override_usage("ov peek TARGET [FILE] [OPTIONS]")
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
            return Err("peek accepts one FILE: ov peek TARGET [FILE] [OPTIONS]".to_owned());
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
            (self.search.is_some(), "--search"),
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
fn read_stdin_buffer(options: &StdinOptions) -> Result<Resolved, String> {
    let (as_directory, as_name, as_mode) = match options.as_path {
        Some(as_path) => {
            let absolute = std::path::absolute(as_path)
                .map_err(|error| format!("--as {}: {error}", display_home_path(as_path)))?;
            let name = absolute
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .ok_or_else(|| format!("--as {}: no file name", display_home_path(as_path)))?;
            let directory = absolute.parent().map(Path::to_path_buf);
            (directory, Some(name), Some(mode::mode_for(&absolute)))
        }
        None => (None, None, None),
    };
    let directory = match (options.cwd, as_directory) {
        (Some(directory), _) => std::path::absolute(directory)
            .map_err(|error| format!("{}: {error}", display_home_path(directory)))?,
        (None, Some(directory)) => directory,
        (None, None) => env::current_dir()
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
        (Some(mime), _) => mode::mode_for_type(mime).map_err(|error| error.to_string())?,
        (None, Some(mode)) => mode,
        (None, None) => mode::mode_for_type(DEFAULT_MIME).map_err(|error| error.to_string())?,
    };
    let path = mode::stdin_path(&directory, mode);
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

pub(crate) fn run() {
    run_arguments(env::args_os().collect());
}

fn run_arguments(arguments: Vec<std::ffi::OsString>) {
    tui::capture_startup_environment();
    install_worker_panic_hook();
    if arguments
        .get(1)
        .is_some_and(|argument| argument == "tmux-pick")
    {
        let args = crate::tmux_pick::Args::try_parse_from(
            arguments[..1].iter().chain(arguments[2..].iter()),
        )
        .unwrap_or_else(|error| exit_parse_error(error));
        let status = crate::tmux_pick::run(args, |request| {
            let arguments = request.arguments();
            let args = PickCli::try_parse_from(arguments).map_err(|error| error.to_string())?;
            args.choose(request.cwd).map_err(|error| error.to_string())
        })
        .unwrap_or_else(|error| {
            diagnostic!("ov tmux: {error}");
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
        let status = crate::fix_org_links::run(args.paths, args.dry_run, |source, path, search| {
            crate::target_selection::org_file_search_target(source, path, search)
                .map(|_| ())
                .map_err(|error| error.to_string())
        })
        .unwrap_or_else(|error| {
            diagnostic!("org-view: {error}");
            2
        });
        process::exit(status);
    }
    if let Some(pick) =
        parse_pick_invocation(&arguments).unwrap_or_else(|error| exit_parse_error(error))
    {
        let status = pick.run().unwrap_or_else(|error| {
            diagnostic!("org-view: {error}");
            2
        });
        process::exit(status);
    }
    let (mut args, peek) =
        parse_invocation(arguments).unwrap_or_else(|error| exit_parse_error(error));
    if let Err(error) = args.normalize_stdin() {
        diagnostic!("org-view: {error}");
        process::exit(2);
    }
    let mut print_frontend = None;
    if let Some(fd) = args.frontend_fd {
        if args.frontend_error(peek).is_some() {
            diagnostic!("org-view: --frontend-fd needs an initial URI; printing needs exactly one and peek is unsupported");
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
                    diagnostic!("org-view: {error}");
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
                tui::faces::load_user_faces();
                tui::run_frontend(uri.to_owned(), args.fps, args.escape_time)
            });
            if let Err(error) = result {
                diagnostic!("org-view: {error}");
                process::exit(1);
            }
            return;
        }
    }
    if peek {
        let directory = if args.files.is_empty() {
            env::current_dir().unwrap_or_else(|error| {
                diagnostic!("org-view: could not read current directory: {error}");
                process::exit(2);
            })
        } else {
            PathBuf::from(".")
        };
        if let Err(error) = args.peek_input(&directory) {
            diagnostic!("org-view: {error}");
            process::exit(2);
        }
    }
    // Faces resolve once, before anything renders.
    tui::faces::load_user_faces();
    let default_fill = args.fill_column.unwrap_or(80);
    let _ = FILL_COLUMNS.set(FillColumns {
        org: args.org_fill_column.unwrap_or(default_fill),
        markdown: args.markdown_fill_column.unwrap_or(default_fill),
    });
    if let Err(error) = args.multiple_files_error() {
        diagnostic!("org-view: {error}");
        process::exit(2);
    }
    let Some(_) = args.files.first() else {
        if let Some(option) = args.stdin_only_option() {
            diagnostic!("org-view: {option} needs - or --stdin (standard input)");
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
            diagnostic!("org-view: this option needs a FILE");
            process::exit(2);
        }
        let directory = env::current_dir().unwrap_or_else(|error| {
            diagnostic!("org-view: could not read current directory: {error}");
            process::exit(1);
        });
        if let Err(error) = tui::run_directory_launcher(
            tui::entry_view::EntryLaunch {
                mode: crate::mode::launcher_mode(),
                invocation_directory: directory,
                root: tui::entry_view::EntryRootStart::Project,
                pick_startup: None,
            },
            args.fps,
            args.escape_time,
        ) {
            diagnostic!("org-view: {error}");
            process::exit(1);
        }
        return;
    };
    // Resolve every file argument before directory and mode routing. Only the
    // first file supplies the initial window's position.
    let first_location = normalize_file_locations(&mut args.files);
    let input_file = &args.files[0];
    if input_file != Path::new("-") && args.stdin_only_option().is_none() {
        let directory = std::path::absolute(input_file).unwrap_or_else(|_| input_file.clone());
        let id_lookup = matches!(
            args.jump
                .as_deref()
                .map(crate::navigation_target::parse_jump),
            Some(Ok(crate::navigation_target::JumpTarget::Id(_)))
        );
        if directory.is_dir() && args.files.len() > 1 {
            diagnostic!("org-view: multiple FILE arguments cannot start with a directory");
            process::exit(2);
        }
        if directory.is_dir() && !id_lookup {
            if let Err(message) = args.directory_picker_error(io::stdout().is_terminal()) {
                diagnostic!("org-view: {message}");
                process::exit(2);
            }
            let invocation_directory = env::current_dir().unwrap_or_else(|error| {
                diagnostic!("org-view: could not read current directory: {error}");
                process::exit(1);
            });
            if let Err(error) = tui::run_directory_launcher(
                tui::entry_view::EntryLaunch {
                    mode: crate::mode::launcher_mode(),
                    invocation_directory,
                    root: tui::entry_view::EntryRootStart::Explicit(directory),
                    pick_startup: None,
                },
                args.fps,
                args.escape_time,
            ) {
                diagnostic!("org-view: {error}");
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
        terminal: io::stdout().is_terminal(),
        color_forced: color_forced(),
    });
    let initial_target = initial_target(&args, first_location.as_ref(), style.to_stdout)
        .unwrap_or_else(|error| {
            diagnostic!("org-view: {error}");
            process::exit(2);
        });
    if args.jump.is_some() && style.to_stdout && !args.zoom && !args.tree {
        diagnostic!("org-view: --jump with --print/--plain/--pretty needs --zoom or --tree");
        process::exit(2);
    }
    let print_view = args.tree || args.zoom && style.to_stdout;
    let interactive = !print_view
        && (args.tui || initial_target.is_some() || (!style.to_stdout && args.bench.is_none()));
    if args.files.len() > 1 && !interactive {
        diagnostic!("org-view: multiple FILE arguments need the interactive viewer");
        process::exit(2);
    }
    // The viewer shows the faces file's problems in *log*; output without
    // it prints them.
    if !interactive {
        for problem in tui::faces::take_problems() {
            diagnostic!("org-view: {problem}");
        }
    }
    let resolved = if input_file == Path::new("-") {
        read_stdin_buffer(&StdinOptions {
            cwd: args.cwd.as_deref(),
            mime: args.mime.as_deref(),
            name: args.name.as_deref(),
            as_path: args.as_path.as_deref(),
            source_context: args.source_context.as_deref(),
        })
        .unwrap_or_else(|error| {
            diagnostic!("org-view: {error}");
            process::exit(2);
        })
    } else if print_frontend.is_some() {
        Resolved {
            path: crate::frontend::virtual_path(input_file.to_str().unwrap_or_default())
                .unwrap_or_else(|error| {
                    diagnostic!("org-view: {error}");
                    process::exit(2);
                }),
            duplicate: None,
        }
    } else if let Some(option) = args.stdin_only_option() {
        diagnostic!("org-view: {option} needs - or --stdin (standard input)");
        process::exit(2);
    } else {
        resolve_input_path(input_file, initial_target.as_ref()).unwrap_or_else(|error| {
            diagnostic!("org-view: {error}");
            process::exit(2);
        })
    };
    if interactive && input_file == Path::new("-") {
        // Standard input was the document; keys come from the terminal.
        if let Err(error) = tui::take_terminal_input() {
            diagnostic!("org-view: {error}");
            process::exit(1);
        }
    }
    let file = resolved.path;
    let load_path = file.clone();
    let preferred = crate::paths::is_stdin_buffer(&file).then(|| mode::mode_for(&file));
    let envelope = crate::worker::WorkerJob::spawn("Initial resource", move |permit| {
        crate::loading::load(
            &load_path,
            None,
            preferred,
            width,
            Some(permit),
            |path, _, loaded_mode, width| {
                if let Some(loaded) = loaded_mode.load_special(path, width) {
                    loaded
                } else {
                    input_safety::read_text_bytes(path).map(|plain| mode::LoadedText {
                        plain,
                        styled: None,
                    })
                }
            },
        )
        .map_err(|error| error.to_string())
    })
    .wait_result()
    .unwrap_or_else(|error| {
        diagnostic!("{}: {error}", display_home_path(&file));
        process::exit(1);
    });
    let mode = envelope.mode;
    // The document viewer shows the warning itself, where stderr would stay
    // hidden under it; every other path prints it.
    let mut duplicate = resolved.duplicate;
    if !(interactive && mode.document().is_some()) {
        if let Some(duplicate) = duplicate.take() {
            diagnostic!("org-view: {}", duplicate.details);
        }
    }
    if mode.document().is_none() {
        if interactive {
            if let Err(error) = tui::run_source(
                &file,
                envelope,
                initial_target,
                args.zoom,
                &args.files[1..],
                args.fps,
                args.escape_time,
            ) {
                diagnostic!("org-view: {error}");
                process::exit(1);
            }
            return;
        }
        let resource = envelope.resource;
        let file = envelope.path;
        let runtime = envelope.mode.create_runtime(&file);
        let diagnostics = runtime
            .prepare_literal(&resource, document::Escapes::Dropped)
            .unwrap_or_else(|error| {
                diagnostic!("{}: {error}", display_home_path(&file));
                process::exit(1)
            });
        for diagnostic in diagnostics.iter() {
            diagnostic!("org-view: {diagnostic}");
        }
        let mut bytes = resource.bytes.to_vec();
        ov_text::sanitize_bytes(&mut bytes);
        let print_pretty = |text: &[u8]| {
            crate::headless::print_source_pretty(
                text,
                &file,
                style.color,
                envelope.mode.highlight().syntax(),
                tui::faces::settings()
                    .syntax_theme
                    .map(|theme| theme.name()),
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
                diagnostic!("org-view: {error}");
                process::exit(2)
            });
            let result = if !args.tree && style.color {
                print_pretty(&output)
            } else {
                io::stdout().write_all(&output)
            };
            if let Err(error) = result {
                if error.kind() != io::ErrorKind::BrokenPipe {
                    diagnostic!("org-view: {error}");
                    process::exit(1);
                }
            }
        } else if style.decorations == Decorations::Plain || args.print && !args.pretty {
            if let Err(error) = io::stdout().write_all(&bytes) {
                if error.kind() != io::ErrorKind::BrokenPipe {
                    diagnostic!("org-view: {error}");
                    process::exit(1);
                }
            }
        } else {
            if let Err(error) = print_pretty(&bytes) {
                diagnostic!("org-view: {error}");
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
    let prepared = crate::worker::WorkerJob::spawn("Initial document", move |permit| {
        let prepared = document::OutlineDocument::prepare_resource_with_structure(
            envelope.mode,
            envelope.resource,
            &envelope.path,
            escapes,
            prepare_structure,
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
    .wait_result()
    .unwrap_or_else(|error| {
        diagnostic!("{}: {error}", display_home_path(&file));
        process::exit(1);
    });
    let (file, source, source_location) = prepared;
    let preparation_failed = !source.diagnostics().is_empty();
    if !interactive {
        for diagnostic in source.diagnostics() {
            diagnostic!("org-view: {diagnostic}");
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
                Some(tui::faces::OUTLINE_ID.ansi),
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
                if let Err(error) = io::stdout().write_all(tree.as_bytes()) {
                    if error.kind() != io::ErrorKind::BrokenPipe {
                        diagnostic!("failed to write tree: {error}");
                        process::exit(1);
                    }
                }
            }
            Err(error) => {
                diagnostic!("org-view: {error}");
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
            tui::DocumentStartup {
                duplicate: duplicate.as_ref(),
                extra_files: &args.files[1..],
                fps: args.fps,
                escape_time: args.escape_time,
            },
        ) {
            // The viewer never showed the warning, so it goes to stderr.
            if let Some(duplicate) = &duplicate {
                diagnostic!("org-view: {}", duplicate.details);
            }
            diagnostic!("org-view: {error}");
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
        mode.render_preview(&source, &file, width, style.color, style.decorations)
            .as_bytes(),
    ) {
        if error.kind() != io::ErrorKind::BrokenPipe {
            diagnostic!("failed to write preview: {error}");
            process::exit(1);
        }
    }
    if !interactive && preparation_failed {
        process::exit(1);
    }
}

/// Isolated CLI regressions fail before any forbidden startup side effect.
#[cfg(all(test, target_os = "linux"))]
pub(crate) mod startup_audit {
    use std::sync::atomic::{AtomicBool, Ordering};
    static FORBID: AtomicBool = AtomicBool::new(false);
    pub(crate) fn forbid() {
        FORBID.store(true, Ordering::Relaxed);
    }
    pub(crate) fn check(action: &str) {
        if FORBID.load(Ordering::Relaxed) {
            use std::io::Write;
            let _ = writeln!(std::io::stderr(), "non-TUI startup attempted {action}");
            // SAFETY: only the isolated CLI test child arms this guard. Exit
            // cannot be swallowed by a background job's panic containment.
            unsafe { libc::_exit(125) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        initial_target, normalize_file_locations, output_style, Cli, OutputChoice, OutputStyle,
    };
    use crate::render::Decorations;
    use clap::{Command, CommandFactory, Parser};

    #[cfg(target_os = "linux")]
    #[test]
    fn non_tui_commands_never_start_listener_detect_wait_or_change_affinity() {
        const CASE: &str = "OV_TEST_NON_TUI_ARGUMENTS";
        if let Ok(arguments) = std::env::var(CASE) {
            super::startup_audit::forbid();
            let arguments: Vec<String> = serde_json::from_str(&arguments).unwrap();
            super::run_arguments(arguments.into_iter().map(Into::into).collect());
            return;
        }
        use std::{
            io::Write,
            process::{Command, Stdio},
        };
        let fixture = crate::test_fixtures::FixtureDir::new(&[
            ("host.org", br#"* Members
#+BEGIN: ov-query :scope "." :entries files :query "(contains GROUPS \"C14\")" :format table :columns "@title,CARD_ID"
stale stored row
#+END:
"#),
            ("member.org", b"#+title: Current member\n* COMMENT meta\n:PROPERTIES:\n:CARD_ID: C22\n:GROUPS: C14\n:END:\n* Content\n"),
            ("plain.org", b"* Alpha\nPlain body\n"),
        ]);
        let repository = fixture.path().to_owned();
        crate::worker::WorkerJob::spawn("Non-TUI CLI fixture", move |permit| {
            for arguments in [&["init", "--quiet"][..], &["add", "--", "plain.org"][..]] {
                let output = permit
                    .run(
                        Command::new("git").current_dir(&repository).args(arguments),
                        std::time::Duration::from_secs(5),
                        1024 * 1024,
                    )
                    .map_err(|error| error.to_string())?;
                if !output.success() {
                    return Err("could not prepare isolated Git fixture".into());
                }
            }
            Ok(())
        })
        .wait_result()
        .unwrap();
        let plain = fixture
            .path()
            .join("plain.org")
            .to_string_lossy()
            .into_owned();
        let host = fixture
            .path()
            .join("host.org")
            .to_string_lossy()
            .into_owned();
        let cases = [
            vec!["ov", &plain],
            vec!["ov", &plain, "--print"],
            vec!["ov", &plain, "--plain"],
            vec!["ov", &plain, "--pretty"],
            vec!["ov", "peek", "Alpha", &plain],
            vec!["ov", &host, "--print", "--plain"],
            vec!["ov", "fix-org-links", "--dry-run", &plain],
            vec!["ov", "--stdin", "--plain"],
        ];
        for mode in ["off", "on"] {
            for arguments in &cases {
                let mut child = Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", "cli::tests::non_tui_commands_never_start_listener_detect_wait_or_change_affinity", "--nocapture"])
                    .env(CASE, serde_json::to_string(arguments).unwrap())
                    .current_dir(fixture.path())
                    .env("OV_UI_ACTIVE_WAIT", mode)
                    .env("OV_UI_WAIT_HINT", "0x00")
                    .env_remove("OV_WORKER_AFFINITY")
                    .env("XDG_CONFIG_HOME", fixture.path().join("config"))
                    .env("XDG_STATE_HOME", fixture.path().join("state"))
                    .env("XDG_DATA_HOME", fixture.path().join("data"))
                    .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
                    .spawn().unwrap();
                let mut input = child.stdin.take().unwrap();
                if arguments.contains(&"--stdin") {
                    input.write_all(b"* Piped\nPipe body\n").unwrap();
                }
                drop(input);
                let output = child.wait_with_output().unwrap();
                assert!(
                    output.status.success(),
                    "{mode} {arguments:?}: {:?} {}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr)
                );
                if arguments.contains(&host.as_str()) {
                    assert!(String::from_utf8_lossy(&output.stdout).contains("Current member"));
                }
            }
        }
    }

    #[test]
    fn diagnostic_writer_preserves_multiline_layout_and_neutralizes_controls() {
        let mut output = Vec::new();
        super::write_diagnostic(
            &mut output,
            format_args!(
                "nested: \x1b]0;title\x07\nAlready replaced:\n\tα.org\r\nUntouched:\n\tβ\r.org \u{009b}2J \u{202e}end\n"
            ),
        )
        .unwrap();
        assert_eq!(
            String::from_utf8(output).unwrap(),
            "nested: ?]0;title?\nAlready replaced:\n\tα.org\r\nUntouched:\n\tβ?.org ??2J \u{fffd}end\n"
        );
    }

    #[test]
    fn directory_snapshot_error_uses_the_diagnostic_writer() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("directory-\x1b]0;title\x07");
        std::fs::create_dir(&directory).unwrap();
        let error =
            crate::worker::WorkerJob::spawn("Directory diagnostic fixture", move |permit| {
                crate::loading::read_file_snapshot(&directory, permit)
                    .map(|_| ())
                    .map_err(|error| error.to_string())
            })
            .wait_result()
            .unwrap_err();
        assert!(error.contains("target is a directory"));
        assert!(error.contains('\x1b') && error.contains('\x07'));
        let mut output = Vec::new();
        super::write_diagnostic(&mut output, format_args!("{error}\n")).unwrap();
        assert!(!output.contains(&0x1b) && !output.contains(&0x07));
        assert!(String::from_utf8(output)
            .unwrap()
            .contains("directory-?]0;title?"));
    }

    fn help_text(mut command: Command, width: usize, long: bool) -> String {
        let mut output = Vec::new();
        command = command.term_width(width).color(clap::ColorChoice::Never);
        if long {
            command.write_long_help(&mut output).unwrap();
        } else {
            command.write_help(&mut output).unwrap();
        }
        ov_text::strip_ansi(&String::from_utf8(output).unwrap())
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn cli_help_groups_options_and_displays_commands_at_desktop_and_phone_widths() {
        for width in [100, 54] {
            for long in [false, true] {
                let help = help_text(Cli::command(), width, long);
                for command in [
                    "ov peek TARGET [FILE] [OPTIONS]",
                    "ov pick [DIR] [OPTIONS]",
                    "ov fix-org-links [OPTIONS] [PATH...]",
                    "ov tmux-pick [OPTIONS]",
                    "Use ov peek --help, ov pick --help, ov tmux-pick --help or ov fix-org-links --help",
                    "Use ./peek, ./pick, ./tmux-pick or ./fix-org-links",
                ] {
                    assert!(
                        help.contains(command),
                        "width={width}: missing {command:?}\n{help}"
                    );
                }
                let headings = [
                    "Output:",
                    "Navigation:",
                    "Layout:",
                    "Standard input:",
                    "Internal / developer:",
                ];
                let positions: Vec<_> = headings
                    .iter()
                    .map(|heading| {
                        help.find(heading)
                            .unwrap_or_else(|| panic!("missing {heading}\n{help}"))
                    })
                    .collect();
                assert!(positions.windows(2).all(|pair| pair[0] < pair[1]), "{help}");
                assert!(help.find("Commands:").unwrap() < positions[0], "{help}");
                let internal = positions[4];
                for option in ["--source-context", "--bench", "--frontend-fd"] {
                    assert!(
                        help.find(option)
                            .is_some_and(|position| position > internal),
                        "{option} should follow the internal heading\n{help}"
                    );
                }
            }
        }
    }

    #[test]
    fn subcommand_help_uses_its_invocation_and_keeps_shared_options() {
        for width in [100, 54] {
            for long in [false, true] {
                let pick = help_text(super::PickCli::command(), width, long);
                assert!(pick.contains("Usage: ov pick"), "{pick}");
                assert!(pick.contains("--query"), "{pick}");
                assert!(pick.contains("--format"), "{pick}");
                let fix = help_text(super::FixOrgLinksCli::command(), width, long);
                assert!(fix.contains("Usage: ov fix-org-links"), "{fix}");
                assert!(fix.contains("--dry-run"), "{fix}");
                let peek = help_text(super::peek_command(), width, long);
                assert!(
                    peek.contains("Usage: ov peek TARGET [FILE] [OPTIONS]"),
                    "{peek}"
                );
                assert!(peek.contains("--jump"), "{peek}");
                assert!(!peek.contains("ov pick [DIR]"), "{peek}");
                assert!(peek.contains("Only an Org ID may omit FILE"), "{peek}");
                let peek_words = peek.split_whitespace().collect::<Vec<_>>().join(" ");
                assert!(
                    peek_words.contains("TARGET supplies --jump, and peek always enables --zoom."),
                    "{peek}"
                );
            }
        }
        for help_flag in ["-h", "--help"] {
            let peek_error =
                super::parse_invocation(["ov", "peek", help_flag].map(std::ffi::OsString::from))
                    .unwrap_err();
            assert_eq!(peek_error.kind(), clap::error::ErrorKind::DisplayHelp);
            assert!(peek_error
                .to_string()
                .contains("Usage: ov peek TARGET [FILE] [OPTIONS]"));
        }
        for help_flag in ["-h", "--help"] {
            let error = super::parse_invocation(
                ["ov", "peek", "42", "notes.org", help_flag].map(std::ffi::OsString::from),
            )
            .unwrap_err();
            assert_eq!(error.kind(), clap::error::ErrorKind::DisplayHelp);
            assert!(error
                .to_string()
                .contains("Usage: ov peek TARGET [FILE] [OPTIONS]"));
        }
        let (literal, peek) = super::parse_invocation(
            ["ov", "peek", "42", "--", "--help"].map(std::ffi::OsString::from),
        )
        .unwrap();
        assert!(peek && literal.zoom);
        assert_eq!(literal.jump.as_deref(), Some("42"));
        assert_eq!(literal.files, [std::path::PathBuf::from("--help")]);
        let pick_error = pick_invocation(&["ov", "pick", "--help"]).unwrap_err();
        assert_eq!(pick_error.kind(), clap::error::ErrorKind::DisplayHelp);
        assert!(pick_error.to_string().contains("Usage: ov pick"));
        let fix_error = super::FixOrgLinksCli::try_parse_from(["ov", "--help"]).unwrap_err();
        assert_eq!(fix_error.kind(), clap::error::ErrorKind::DisplayHelp);
        assert!(fix_error.to_string().contains("Usage: ov fix-org-links"));
    }

    #[test]
    fn file_location_admission_normalizes_all_paths_and_respects_explicit_targets() {
        use crate::{navigation_target::InitialTarget, test_fixtures::FixtureDir};
        let files = FixtureDir::new(&[
            ("first file.org", b"* First\n"),
            ("second.md", b"Second\n"),
            ("literal.org:7", b"literal\n"),
        ]);
        let first = files.path().join("first file.org");
        let second = files.path().join("second.md");
        let mut paths = vec![
            first.with_file_name("first file.org:2:3"),
            second.with_file_name("second.md:9"),
        ];
        let location = normalize_file_locations(&mut paths).unwrap();
        assert_eq!(paths, [first.clone(), second]);
        assert_eq!((location.line, location.column), (2, 3));
        assert!(matches!(
            initial_target(
                &Cli::try_parse_from(["ov", "x.org"]).unwrap(),
                Some(&location),
                false,
            )
            .unwrap(),
            Some(InitialTarget::Source { line: 2, column: 3 })
        ));
        assert!(matches!(
            initial_target(
                &Cli::try_parse_from(["ov", "x.org", "--jump", "4"]).unwrap(),
                Some(&location),
                false,
            )
            .unwrap(),
            Some(InitialTarget::Jump(_))
        ));
        assert!(matches!(
            initial_target(
                &Cli::try_parse_from(["ov", "x.org", "--search", "term"]).unwrap(),
                Some(&location),
                false,
            )
            .unwrap(),
            Some(InitialTarget::Search(_))
        ));
        assert!(initial_target(
            &Cli::try_parse_from(["ov", "x.org", "--print"]).unwrap(),
            Some(&location),
            true,
        )
        .unwrap()
        .is_none());
        let redirected = output_style(OutputChoice {
            print: false,
            plain: false,
            pretty: false,
            terminal: false,
            color_forced: false,
        });
        assert!(redirected.to_stdout);
        assert!(initial_target(
            &Cli::try_parse_from(["ov", "x.org"]).unwrap(),
            Some(&location),
            redirected.to_stdout,
        )
        .unwrap()
        .is_none());
        let mut literal = vec![files.path().join("literal.org:7")];
        assert!(normalize_file_locations(&mut literal).is_none());
        assert_eq!(literal[0], files.path().join("literal.org:7"));
    }

    fn choice(flags: &str, terminal: bool, color_forced: bool) -> OutputChoice {
        OutputChoice {
            print: flags.contains("print"),
            plain: flags.contains("plain"),
            pretty: flags.contains("pretty"),
            terminal,
            color_forced,
        }
    }

    fn style(to_stdout: bool, decorations: Decorations, color: bool) -> OutputStyle {
        OutputStyle {
            to_stdout,
            decorations,
            color,
        }
    }

    fn invocation(arguments: &[&str]) -> Result<(Cli, bool), clap::Error> {
        super::parse_invocation(
            arguments
                .iter()
                .map(|argument| std::ffi::OsString::from(*argument)),
        )
    }

    fn pick_invocation(arguments: &[&str]) -> Result<Option<super::PickCli>, clap::Error> {
        super::parse_pick_invocation(
            &arguments
                .iter()
                .map(|argument| std::ffi::OsString::from(*argument))
                .collect::<Vec<_>>(),
        )
    }

    #[test]
    fn pick_has_its_own_options_and_reserves_only_the_first_literal_argument() {
        let args = pick_invocation(&["ov", "pick"]).unwrap().unwrap();
        assert!(args.directory.is_none());
        assert!(args.query.is_empty());
        assert!(!args.single);
        assert!(matches!(args.format, super::PickFormat::Text));
        assert!(args.types.is_empty());
        assert!(args.height.is_none());
        let args = pick_invocation(&[
            "ov",
            "pick",
            "src",
            "--query",
            "# EntryWindow",
            "--single",
            "--format",
            "jsonl",
        ])
        .unwrap()
        .unwrap();
        assert_eq!(args.directory, Some("src".into()));
        assert_eq!(args.query, "# EntryWindow");
        assert!(args.single);
        assert!(matches!(args.format, super::PickFormat::Jsonl));
        let typed = pick_invocation(&[
            "ov",
            "pick",
            "--types",
            "directory,file",
            "--format",
            "paths0",
        ])
        .unwrap()
        .unwrap();
        assert!(matches!(
            typed.types.as_slice(),
            [super::PickType::Directory, super::PickType::File]
        ));
        assert!(matches!(
            pick_invocation(&["ov", "pick", "--format", "paths0"])
                .unwrap()
                .unwrap()
                .format,
            super::PickFormat::Paths0
        ));
        for arguments in [
            vec!["ov", "./pick"],
            vec!["ov", "--", "pick"],
            vec!["ov", "--plain", "pick"],
            vec!["ov", "notes.org", "--name", "pick"],
        ] {
            assert!(pick_invocation(&arguments).unwrap().is_none());
            assert!(invocation(&arguments).is_ok());
        }
        assert_eq!(
            pick_invocation(&["ov", "pick", "--help"])
                .unwrap_err()
                .kind(),
            clap::error::ErrorKind::DisplayHelp
        );
    }

    #[test]
    fn pick_parses_standalone_height_values_without_a_viewer_flag() {
        for (value, expected) in [
            ("12", crate::tui::terminal_region::Height::Rows(12)),
            ("35%", crate::tui::terminal_region::Height::Percent(35)),
            ("auto", crate::tui::terminal_region::Height::Auto),
        ] {
            let args = pick_invocation(&["ov", "pick", "--height", value])
                .unwrap()
                .unwrap();
            assert_eq!(args.height, Some(expected));
        }
        for value in ["0", "101%", "invalid"] {
            assert!(pick_invocation(&["ov", "pick", "--height", value]).is_err());
        }
        assert!(pick_invocation(&["ov", "pick", "--height"]).is_err());
    }

    #[test]
    fn pick_rejects_viewer_options_multiple_directories_and_unknown_formats() {
        for flag in [
            "--print",
            "--plain",
            "--pretty",
            "--tree",
            "--tui",
            "--stdin",
            "--zoom",
            "--jump",
            "--search",
            "--frontend-fd",
            "--cwd",
            "--mime",
            "--source-context",
        ] {
            assert!(pick_invocation(&["ov", "pick", flag]).is_err(), "{flag}");
        }
        assert!(pick_invocation(&["ov", "pick", "one", "two"]).is_err());
        assert!(pick_invocation(&["ov", "pick", "--format", "csv"]).is_err());
        assert!(pick_invocation(&["ov", "pick", "--types", "other"]).is_err());
    }

    #[test]
    fn pick_directory_resolution_retains_raw_lookup_spelling() {
        use crate::test_fixtures::FixtureDir;
        use std::os::unix::{ffi::OsStringExt, fs::symlink};
        let fixture = FixtureDir::new(&[("actual/child/file.txt", b"body"), ("file.txt", b"file")]);
        symlink(
            fixture.path().join("actual/child"),
            fixture.path().join("alias"),
        )
        .unwrap();
        let args = pick_invocation(&["ov", "pick", "alias/.."])
            .unwrap()
            .unwrap();
        let launch = args.launch(fixture.path()).unwrap();
        let super::tui::entry_view::EntryRootStart::Explicit(root) = launch.root else {
            panic!("explicit root expected")
        };
        assert_eq!(
            root.as_os_str(),
            fixture.path().join("alias/..").as_os_str()
        );
        assert_eq!(
            std::fs::canonicalize(&root).unwrap(),
            fixture.path().join("actual")
        );
        assert!(pick_invocation(&["ov", "pick", "file.txt"])
            .unwrap()
            .unwrap()
            .launch(fixture.path())
            .is_err());
        assert!(pick_invocation(&["ov", "pick", "-"])
            .unwrap()
            .unwrap()
            .launch(fixture.path())
            .is_err());
        let raw_name = std::ffi::OsString::from_vec(b"raw-\xff".to_vec());
        let args = super::parse_pick_invocation(&["ov".into(), "pick".into(), raw_name.clone()])
            .unwrap()
            .unwrap();
        assert_eq!(args.directory.unwrap().as_os_str(), raw_name);
    }

    #[test]
    fn peek_delegates_target_and_output_options() {
        for target in [
            "42",
            "line:42",
            "id:org:example",
            "org:example",
            "heading:Review",
            "<<anchor>>",
        ] {
            for flag in ["--print", "--plain", "--pretty", "--zoom"] {
                let (args, peek) = invocation(&["ov", "peek", target, "notes.org", flag]).unwrap();
                let existing =
                    Cli::try_parse_from(["ov", "notes.org", "--jump", target, "--zoom", flag]);
                // A redundant --zoom is accepted by peek without injecting a duplicate.
                assert!(peek);
                assert!(args.zoom);
                assert_eq!(args.jump.as_deref(), Some(target));
                assert_eq!(args.files, [std::path::PathBuf::from("notes.org")]);
                if flag != "--zoom" {
                    let existing = existing.unwrap();
                    for terminal in [false, true] {
                        let output = |args: &Cli| {
                            output_style(OutputChoice {
                                print: args.print,
                                plain: args.plain,
                                pretty: args.pretty,
                                terminal,
                                color_forced: false,
                            })
                        };
                        assert_eq!(output(&args), output(&existing));
                    }
                }
            }
        }
        for terminal in [false, true] {
            let (args, _) = invocation(&["ov", "peek", "heading:Review", "notes.org"]).unwrap();
            assert_eq!(
                output_style(OutputChoice {
                    print: args.print,
                    plain: args.plain,
                    pretty: args.pretty,
                    terminal,
                    color_forced: false
                })
                .to_stdout,
                !terminal
            );
        }
    }

    #[test]
    fn peek_errors_and_literal_paths_keep_invocations_distinct() {
        for arguments in [
            vec!["ov", "peek"],
            vec!["ov", "peek", "--plain"],
            vec!["ov", "peek", "x", "a.org", "--search", "query"],
            vec!["ov", "peek", "x", "a.org", "--bench"],
            vec!["ov", "peek", "x", "a.org", "--jump", "y"],
        ] {
            let error = invocation(&arguments).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("Usage: ov peek TARGET [FILE] [OPTIONS]"),
                "{arguments:?}: {error}"
            );
        }
        assert_eq!(
            invocation(&["ov", "peek", "--help"]).unwrap_err().kind(),
            clap::error::ErrorKind::DisplayHelp
        );
        for arguments in [
            vec!["ov", "./peek"],
            vec!["ov", "--", "peek"],
            vec!["ov", "--plain", "peek"],
            vec!["ov", "notes.org", "--name", "peek"],
        ] {
            assert!(!invocation(&arguments).unwrap().1);
        }
        for arguments in [
            vec!["ov", "peek", "heading:Review"],
            vec!["ov", "peek", "line:0", "notes.org"],
            vec!["ov", "peek", "id:"],
            vec!["ov", "peek", "", "notes.org"],
            vec!["ov", "peek", "heading:", "notes.org"],
            vec!["ov", "peek", "<<>>", "notes.org"],
            vec!["ov", "peek", "x", "a.org", "b.org"],
        ] {
            let (mut args, _) = invocation(&arguments).unwrap();
            assert!(
                args.peek_input(std::path::Path::new(".")).is_err(),
                "{arguments:?}"
            );
        }
        use std::os::unix::ffi::OsStringExt;
        let file = std::ffi::OsString::from_vec(b"notes-\xff.org".to_vec());
        let (args, _) = super::parse_invocation([
            "ov".into(),
            "peek".into(),
            "line:1".into(),
            file.clone(),
            "--plain".into(),
        ])
        .unwrap();
        assert_eq!(args.files, [std::path::PathBuf::from(file)]);
    }

    #[test]
    fn peek_stdin_forms_share_normalization_and_reject_named_files() {
        let inputs = [
            vec!["ov", "peek", "heading:Review", "--stdin", "--plain"],
            vec!["ov", "peek", "heading:Review", "-", "--plain"],
            vec!["ov", "peek", "heading:Review", "-", "--stdin", "--plain"],
        ];
        for input in inputs {
            let (mut args, peek) = invocation(&input).unwrap();
            assert!(peek);
            args.normalize_stdin().unwrap();
            args.peek_input(std::path::Path::new(".")).unwrap();
            assert_eq!(args.files, [std::path::PathBuf::from("-")]);
            assert_eq!(args.jump.as_deref(), Some("heading:Review"));
            assert!(args.zoom && args.plain);
        }
        let (mut args, _) =
            invocation(&["ov", "peek", "heading:Review", "notes.org", "--stdin"]).unwrap();
        assert_eq!(
            args.normalize_stdin().unwrap_err(),
            "--stdin cannot be combined with a FILE (use one or the other)"
        );
    }

    #[test]
    fn file_free_peek_uses_git_root_and_existing_id_resolution() {
        use crate::{
            navigation_target::{InitialTarget, JumpTarget},
            paths::resolve_input_path,
            test_fixtures::FixtureDir,
        };
        let document = b"* Review\n:PROPERTIES:\n:ID: org:example\n:END:\nbody\n";
        let fixture = FixtureDir::new(&[
            (".git", b"gitdir: elsewhere\n"),
            ("notes/entry.org", document),
            ("subdir/child/place.txt", b"subdir"),
        ]);
        let nested = fixture.path().join("subdir/child");
        for directory in [fixture.path(), nested.as_path()] {
            let (mut args, _) = invocation(&["ov", "peek", "id:org:example"]).unwrap();
            args.peek_input(directory).unwrap();
            assert_eq!(args.files, [fixture.path().to_owned()]);
            let target = InitialTarget::Jump(JumpTarget::Id("org:example".into()));
            let resolved = resolve_input_path(&args.files[0], Some(&target)).unwrap();
            assert_eq!(resolved.path, fixture.path().join("notes/entry.org"));
            assert!(resolved.duplicate.is_none());
        }
        let absent = InitialTarget::Jump(JumpTarget::Id("org:missing".into()));
        assert_eq!(
            resolve_input_path(fixture.path(), Some(&absent))
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::NotFound
        );
        assert_eq!(super::peek_search_root(&nested), fixture.path());
        let outside = FixtureDir::new(&[("nested/file.org", document)]);
        assert_eq!(super::peek_search_root(outside.path()), outside.path());
        let (mut explicit, _) = invocation(&["ov", "peek", "id:org:example", "subdir"]).unwrap();
        explicit.peek_input(fixture.path()).unwrap();
        assert_eq!(explicit.files, [std::path::PathBuf::from("subdir")]);
    }

    #[test]
    fn multiple_files_preserve_arguments_and_target_the_first_file() {
        let args = Cli::try_parse_from([
            "ov", "one.org", "two.md", "three.rs", "--jump", "line:3", "--zoom",
        ])
        .unwrap();
        assert_eq!(
            args.files,
            ["one.org", "two.md", "three.rs"].map(std::path::PathBuf::from)
        );
        assert_eq!(args.multiple_files_error(), Ok(()));
        assert_eq!(args.jump.as_deref(), Some("line:3"));
        assert!(args.zoom);
        let args = Cli::try_parse_from(["ov", "one.org", "two.md", "--search", "body"]).unwrap();
        assert_eq!(args.multiple_files_error(), Ok(()));
        assert_eq!(args.search.as_deref(), Some("body"));
    }

    #[test]
    fn multiple_files_reject_stdout_and_stdin_combinations() {
        for flag in ["--print", "--plain", "--pretty", "--tree", "--bench"] {
            let args = Cli::try_parse_from(["ov", "one.org", "two.md", flag]).unwrap();
            assert!(args
                .multiple_files_error()
                .unwrap_err()
                .contains("interactive viewer"));
        }
        for files in [["-", "two.md"], ["one.org", "-"]] {
            let args = Cli::try_parse_from(["ov", files[0], files[1]]).unwrap();
            assert!(args
                .multiple_files_error()
                .unwrap_err()
                .contains("standard input"));
        }
    }

    #[test]
    fn output_style_follows_the_decision_table() {
        use Decorations::{Plain, Terminal};
        // No terminal: stdout, plain unless explicit --pretty forces colour.
        assert_eq!(
            output_style(choice("", false, false)),
            style(true, Plain, false)
        );
        assert_eq!(
            output_style(choice("print", false, false)),
            style(true, Plain, false)
        );
        assert_eq!(
            output_style(choice("pretty", false, false)),
            style(true, Terminal, true)
        );
        assert_eq!(
            output_style(choice("pretty", false, true)),
            style(true, Terminal, true)
        );
        assert_eq!(
            output_style(choice("plain", false, true)),
            style(true, Plain, false)
        );
        // A terminal: the viewer, unless a flag asks for stdout; then pretty.
        assert_eq!(
            output_style(choice("", true, false)),
            style(false, Terminal, true)
        );
        assert_eq!(
            output_style(choice("print", true, false)),
            style(true, Terminal, true)
        );
        assert_eq!(
            output_style(choice("pretty", true, false)),
            style(true, Terminal, true)
        );
        assert_eq!(
            output_style(choice("plain", true, true)),
            style(true, Plain, false)
        );
    }

    #[test]
    fn a_directory_needs_a_terminal_and_no_output_flags() {
        let parse = |flags: &[&str]| {
            let mut args = vec!["ov", "notes"];
            args.extend_from_slice(flags);
            Cli::try_parse_from(args).unwrap()
        };
        assert_eq!(parse(&[]).directory_picker_error(true), Ok(()));
        assert_eq!(parse(&["--tui"]).directory_picker_error(true), Ok(()));
        let no_terminal = parse(&[]).directory_picker_error(false).unwrap_err();
        assert!(no_terminal.contains("needs a terminal"), "{no_terminal}");
        for flag in ["--print", "--plain", "--pretty", "--tree", "--bench"] {
            let error = parse(&[flag]).directory_picker_error(true).unwrap_err();
            assert!(error.contains(flag), "{flag}: {error}");
        }
        let error = parse(&["--search", "x"])
            .directory_picker_error(true)
            .unwrap_err();
        assert!(error.contains("--search"), "{error}");
        let error = parse(&["--jump", "line:3"])
            .directory_picker_error(true)
            .unwrap_err();
        assert!(error.contains("--jump"), "{error}");
    }

    #[test]
    fn plain_and_pretty_conflict_and_no_pretty_is_plain() {
        assert!(Cli::try_parse_from(["ov", "a.org", "--plain", "--pretty"]).is_err());
        assert!(Cli::try_parse_from(["ov", "a.org", "--no-pretty", "--pretty"]).is_err());
        assert!(
            Cli::try_parse_from(["ov", "a.org", "--no-pretty"])
                .unwrap()
                .plain
        );
        assert!(Cli::try_parse_from(["ov", "a.org", "--tui", "--pretty"]).is_err());
    }

    #[test]
    fn fps_policy_is_explicit_for_every_interactive_cli_route() {
        for policy in ["none", "no", "auto", "30", "60", "120"] {
            let expected = policy.parse::<crate::tui::FpsPolicy>().unwrap();
            for mut arguments in [
                vec!["ov"],
                vec!["ov", "notes.org"],
                vec!["ov", "source.rs", "--tui"],
                vec!["ov", "directory/"],
                vec!["ov", "--frontend-fd", "3", "cards:C1"],
            ] {
                arguments.extend(["--fps", policy]);
                assert_eq!(Cli::try_parse_from(arguments).unwrap().fps, Some(expected));
            }
            assert_eq!(
                super::PickCli::try_parse_from(["ov pick", "--fps", policy])
                    .unwrap()
                    .fps,
                Some(expected)
            );
        }
        assert_eq!(Cli::try_parse_from(["ov", "notes.org"]).unwrap().fps, None);
        assert_eq!(
            super::PickCli::try_parse_from(["ov pick"]).unwrap().fps,
            None
        );
        for invalid in ["0", "240", "unrestricted", "fast"] {
            assert!(Cli::try_parse_from(["ov", "--fps", invalid]).is_err());
            assert!(super::PickCli::try_parse_from(["ov pick", "--fps", invalid]).is_err());
        }
        for incompatible in ["--print", "--plain", "--pretty", "--tree", "--bench"] {
            assert!(
                Cli::try_parse_from(["ov", "notes.org", "--fps", "auto", incompatible]).is_err()
            );
        }
    }

    #[test]
    fn escape_time_flag_accepts_zero_through_one_thousand_on_viewer_and_pick() {
        for value in ["0", "10", "1000"] {
            assert_eq!(
                Cli::try_parse_from(["ov", "notes.org", "--escape-time", value])
                    .unwrap()
                    .escape_time,
                Some(value.parse().unwrap())
            );
            assert_eq!(
                super::PickCli::try_parse_from(["ov pick", "--escape-time", value])
                    .unwrap()
                    .escape_time,
                Some(value.parse().unwrap())
            );
        }
        for value in ["-1", "1001", "nope"] {
            assert!(Cli::try_parse_from(["ov", "notes.org", "--escape-time", value]).is_err());
            assert!(super::PickCli::try_parse_from(["ov pick", "--escape-time", value]).is_err());
        }
        assert_eq!(
            Cli::try_parse_from(["ov", "notes.org"])
                .unwrap()
                .escape_time,
            None
        );
        assert_eq!(
            super::PickCli::try_parse_from(["ov pick"])
                .unwrap()
                .escape_time,
            None
        );
    }

    #[test]
    fn standalone_invocation_and_interactive_flags_remain_available() {
        assert!(Cli::try_parse_from(["ov"]).unwrap().files.is_empty());
        let args = Cli::try_parse_from(["ov", "example.org", "--bench"]).unwrap();
        assert_eq!(args.bench, Some(1000));
        assert!(Cli::try_parse_from(["ov", "example.org", "--tui", "--plain"]).is_err());
        assert_eq!(
            Cli::try_parse_from(["ov", "example.org", "--jump", "line:42"])
                .unwrap()
                .jump
                .as_deref(),
            Some("line:42")
        );
        assert_eq!(
            Cli::try_parse_from(["ov", "example.org", "--search", "needle"])
                .unwrap()
                .search
                .as_deref(),
            Some("needle")
        );
        assert!(
            Cli::try_parse_from(["ov", "example.org", "--jump", "42", "--search", "needle"])
                .is_err()
        );
        assert!(
            Cli::try_parse_from(["ov", "example.org", "--tree"])
                .unwrap()
                .tree
        );
        assert!(
            Cli::try_parse_from([
                "ov",
                "example.org",
                "--jump",
                "id:org:abc",
                "--zoom",
                "--print"
            ])
            .unwrap()
            .zoom
        );
        assert!(Cli::try_parse_from(["ov", "example.org", "--zoom"]).is_err());
        assert!(Cli::try_parse_from(["ov", "example.org", "--tree", "--tui"]).is_err());
        let fill = Cli::try_parse_from([
            "ov",
            "example.md",
            "--fill-column",
            "90",
            "--markdown-fill-column",
            "72",
        ])
        .unwrap();
        assert_eq!(
            (fill.fill_column, fill.markdown_fill_column),
            (Some(90), Some(72))
        );
        assert!(Cli::try_parse_from(["ov", "example.org", "--org-fill-column", "19"]).is_err());
    }
    #[test]
    fn frontend_arguments_reject_silently_ignored_options() {
        for option in [
            "--width",
            "--fill-column",
            "--org-fill-column",
            "--markdown-fill-column",
        ] {
            assert!(
                Cli::try_parse_from(["ov", "--frontend-fd", "3", option, "80", "cards:C1"])
                    .is_err()
            );
        }
        let args =
            Cli::try_parse_from(["ov", "--frontend-fd", "3", "cards:C1", "cards:C2"]).unwrap();
        assert!(args.frontend_error(false).is_some());
        let printed = Cli::try_parse_from([
            "ov",
            "--frontend-fd",
            "3",
            "--pretty",
            "cards:C1",
            "cards:C2",
        ])
        .unwrap();
        assert!(printed.frontend_error(false).is_some());
        let args = Cli::try_parse_from(["ov", "--frontend-fd", "3", "cards:C1"]).unwrap();
        assert!(args.frontend_error(true).is_some());
        assert!(args.frontend_error(false).is_none());
    }
}
