//! Read-only terminal preview and interactive explorer for Org documents.

#[cfg(test)]
mod alloc_count;
mod document;
mod input_safety;
mod latex;
mod paths;
mod render;
mod source_outline;
mod tui;

use clap::Parser;
use document::ViewKind;
use paths::display_home_path;
use render::{install_worker_panic_hook, render, FillColumns, FILL_COLUMNS};
use std::ffi::OsString;
use std::io::{self, IsTerminal, Write};
use std::os::unix::ffi::OsStringExt;
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{self, Command},
    time::Instant,
};

fn is_view_alias(program: &str) -> bool {
    matches!(
        Path::new(program)
            .file_name()
            .and_then(|name| name.to_str()),
        Some("org-view" | "ov")
    )
}

#[derive(Debug, Parser)]
#[command(
    name = "org-view",
    version,
    about = "Read-only Org and Markdown preview and outline explorer"
)]
struct Cli {
    /// Org, Markdown, or source file to open
    #[arg(value_name = "FILE")]
    file: Option<PathBuf>,
    /// Render to stdout instead of opening the interactive explorer
    #[arg(long, conflicts_with = "tui")]
    print: bool,
    /// Render uncolored text to stdout
    #[arg(long, conflicts_with = "tui")]
    plain: bool,
    /// Open the interactive explorer, including through c-org-preview
    #[arg(long, conflicts_with_all = ["print", "plain", "bench"])]
    tui: bool,
    /// Start at a raw line, Org ID, <<anchor>>, or matching heading (use line:, id:, heading: to disambiguate)
    #[arg(long, value_name = "TARGET", conflicts_with_all = ["search", "bench"])]
    jump: Option<String>,
    /// Open with incremental search active and this query entered
    #[arg(long, value_name = "QUERY", conflicts_with_all = ["jump", "print", "plain", "bench"])]
    search: Option<String>,
    /// Print the heading or source-symbol tree and exit
    #[arg(long, conflicts_with_all = ["tui", "search", "bench"])]
    tree: bool,
    /// Narrow to the jump target's heading; interactive or printable
    #[arg(long, requires = "jump", conflicts_with = "bench")]
    zoom: bool,
    /// Static preview width in terminal columns
    #[arg(long, value_name = "COLUMNS")]
    width: Option<usize>,
    /// Preferred paragraph width for Org and Markdown (capped at the viewport)
    #[arg(long, value_name = "COLUMNS", value_parser = parse_fill_column)]
    fill_column: Option<usize>,
    /// Org paragraph width, overriding --fill-column
    #[arg(long, value_name = "COLUMNS", value_parser = parse_fill_column)]
    org_fill_column: Option<usize>,
    /// Markdown paragraph width, overriding --fill-column
    #[arg(long, value_name = "COLUMNS", value_parser = parse_fill_column)]
    markdown_fill_column: Option<usize>,
    /// Time N plain renders (default: 1000)
    #[arg(long, value_name = "N", num_args = 0..=1, default_missing_value = "1000", conflicts_with = "tui")]
    bench: Option<usize>,
}

/// Whether the static preview is coloured. `--plain` never is; `--print` is
/// when stdout is a terminal or `CLICOLOR_FORCE` is set to anything but `0`
/// (how benchmarks measure the coloured path on a pipe). Without either flag
/// (the `c-org-preview` form that fzf runs with stdout on a pipe) the preview
/// stays coloured.
fn preview_color(print: bool, plain: bool, terminal: bool, forced: bool) -> bool {
    !plain && (!print || terminal || forced)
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

/// The file to view, as an absolute path so link, editor and Git lookups do
/// not depend on a bare relative name such as `x.org` having a parent.
fn resolve_input_path(path: &Path, target: Option<&tui::InitialTarget>) -> io::Result<PathBuf> {
    let path = &std::path::absolute(path)?;
    if !path.is_dir() {
        return Ok(path.to_owned());
    }
    let Some(tui::InitialTarget::Jump(tui::JumpTarget::Id(id))) = target else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a directory needs --jump id:ORG-ID",
        ));
    };
    // Search every Org file, including hidden and ignored ones, so an ID is
    // found wherever it lives and duplicates cannot hide from the check.
    let output = Command::new("rg")
        .args([
            "--no-config",
            "--no-ignore",
            "--hidden",
            "--glob-case-insensitive",
            "--files-with-matches",
            "--null",
            "--fixed-strings",
            "--glob",
            "*.org",
            "--glob",
            "*.org_archive",
            "--glob",
            "!.git",
            "--",
        ])
        .arg(id)
        .arg(path)
        .output()
        .map_err(|error| {
            io::Error::new(error.kind(), format!("directory lookup needs rg: {error}"))
        })?;
    // Exit code 2 means some path could not be read; matches found elsewhere
    // still count.
    let partial = output.status.code() == Some(2) && !output.stdout.is_empty();
    if !output.status.success() && output.status.code() != Some(1) && !partial {
        return Err(io::Error::other(format!(
            "rg failed while searching {}: {}",
            display_home_path(path),
            input_safety::external_message(&output.stderr)
        )));
    }
    let mut found = Vec::new();
    for candidate in output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|bytes| !bytes.is_empty())
    {
        let candidate = PathBuf::from(OsString::from_vec(candidate.to_vec()));
        let bytes = fs::read(&candidate).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("{}: {error}", display_home_path(&candidate)),
            )
        })?;
        if tui::org_id_in_file(&String::from_utf8_lossy(&bytes), id)? {
            found.push(candidate);
        }
    }
    found.sort();
    match found.len() {
        0 => Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("Org ID {id:?} not found below {}", display_home_path(path)),
        )),
        1 => Ok(found.remove(0)),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "Org ID {id:?} occurs in more than one file below {}: {}",
                display_home_path(path),
                found
                    .iter()
                    .map(|file| display_home_path(file))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        )),
    }
}

fn main() {
    install_worker_panic_hook();
    let program = env::args().next().unwrap_or_default();
    let args = Cli::parse();
    let default_fill = args.fill_column.unwrap_or(80);
    let _ = FILL_COLUMNS.set(FillColumns {
        org: args.org_fill_column.unwrap_or(default_fill),
        markdown: args.markdown_fill_column.unwrap_or(default_fill),
    });
    let Some(input_file) = args.file.as_ref() else {
        if args.print
            || args.plain
            || args.tree
            || args.jump.is_some()
            || args.search.is_some()
            || args.zoom
            || args.bench.is_some()
        {
            eprintln!("org-view: this option needs a FILE");
            process::exit(2);
        }
        let directory = env::current_dir().unwrap_or_else(|error| {
            eprintln!("org-view: could not read current directory: {error}");
            process::exit(1);
        });
        if let Err(error) = tui::run_file_picker(&directory) {
            eprintln!("org-view: {error}");
            process::exit(1);
        }
        return;
    };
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
    let initial_target = args
        .jump
        .as_deref()
        .map(tui::parse_jump)
        .transpose()
        .unwrap_or_else(|error| {
            eprintln!("org-view: {error}");
            process::exit(2);
        })
        .map(tui::InitialTarget::Jump)
        .or_else(|| args.search.clone().map(tui::InitialTarget::Search));
    if args.jump.is_some() && (args.print || args.plain) && !args.zoom && !args.tree {
        eprintln!("org-view: --jump with --print/--plain needs --zoom or --tree");
        process::exit(2);
    }
    let print_view = args.tree || args.zoom && (args.print || args.plain);
    let interactive = !print_view
        && (args.tui
            || initial_target.is_some()
            || (is_view_alias(&program) && !args.print && !args.plain && args.bench.is_none()));
    let file = resolve_input_path(input_file, initial_target.as_ref()).unwrap_or_else(|error| {
        eprintln!("org-view: {error}");
        process::exit(2);
    });
    if ViewKind::of(&file) == ViewKind::Source {
        let mut bytes = input_safety::read_text_bytes(&file).unwrap_or_else(|error| {
            eprintln!("{}: {error}", display_home_path(&file));
            process::exit(1);
        });
        input_safety::sanitize_bytes(&mut bytes);
        if args.tree {
            let symbols = source_outline::parse(&file, &bytes);
            let mut output = io::stdout().lock();
            for symbol in symbols {
                if let Err(error) = writeln!(
                    output,
                    "{:>5} {}{}",
                    symbol.line,
                    "  ".repeat(symbol.depth.min(20)),
                    symbol.label
                ) {
                    if error.kind() != io::ErrorKind::BrokenPipe {
                        eprintln!("org-view: {error}");
                        process::exit(1);
                    }
                    break;
                }
            }
        } else if args.zoom && (args.print || args.plain) {
            let symbols = source_outline::parse(&file, &bytes);
            let selection = match initial_target.as_ref() {
                Some(tui::InitialTarget::Jump(tui::JumpTarget::Heading(query))) => {
                    source_outline::resolve_symbol(&symbols, &format!("heading:{query}"))
                        .unwrap_or_else(|error| {
                            eprintln!("org-view: {error}");
                            process::exit(2)
                        })
                }
                Some(tui::InitialTarget::Jump(tui::JumpTarget::Line(line))) => {
                    symbols.iter().rposition(|symbol| symbol.line <= *line)
                }
                _ => None,
            }
            .unwrap_or_else(|| {
                eprintln!("org-view: no source symbol matches --jump");
                process::exit(2)
            });
            let current = &symbols[selection];
            let end = symbols
                .iter()
                .skip(selection + 1)
                .find(|symbol| symbol.depth <= current.depth)
                .map_or(
                    bytes.iter().filter(|byte| **byte == b'\n').count() + 1,
                    |symbol| symbol.line,
                );
            let mut output = io::stdout();
            for (index, line) in bytes.split_inclusive(|byte| *byte == b'\n').enumerate() {
                if index + 1 >= current.line && index + 1 < end {
                    if let Err(error) = output.write_all(line) {
                        if error.kind() != io::ErrorKind::BrokenPipe {
                            eprintln!("org-view: {error}");
                            process::exit(1);
                        }
                        break;
                    }
                }
            }
        } else if interactive {
            if let Err(error) = tui::run_source(&file, initial_target) {
                eprintln!("org-view: {error}");
                process::exit(1);
            }
        } else if args.plain || args.print {
            if let Err(error) = io::stdout().write_all(&bytes) {
                if error.kind() != io::ErrorKind::BrokenPipe {
                    eprintln!("org-view: {error}");
                    process::exit(1);
                }
            }
        } else {
            let mut printer = bat::PrettyPrinter::new();
            printer
                .input(bat::Input::from_bytes(&bytes).name(&file))
                .line_numbers(false)
                .header(false);
            if let Err(error) = printer.print() {
                eprintln!("org-view: {error}");
                process::exit(1);
            }
        }
        return;
    }
    let raw_source = input_safety::read_text_bytes(&file)
        .and_then(|bytes| String::from_utf8(bytes).map_err(io::Error::other))
        .unwrap_or_else(|error| {
            eprintln!("{}: {error}", display_home_path(&file));
            process::exit(1);
        });
    let source = document::OutlineDocument::from_source(ViewKind::of(&file), &raw_source, &file);
    if print_view {
        let color = args.print
            && preview_color(true, args.plain, io::stdout().is_terminal(), color_forced());
        let result = if args.tree {
            tui::print_tree(&source, width, initial_target, args.zoom, color)
        } else {
            tui::print_zoomed_contents(&source, &file, width, initial_target, color)
        };
        match result {
            Ok(tree) => {
                if let Err(error) = io::stdout().write_all(tree.as_bytes()) {
                    if error.kind() != io::ErrorKind::BrokenPipe {
                        eprintln!("failed to write tree: {error}");
                        process::exit(1);
                    }
                }
            }
            Err(error) => {
                eprintln!("org-view: {error}");
                process::exit(2);
            }
        }
    } else if interactive {
        if let Err(error) = tui::run(&source, &file, initial_target, args.zoom) {
            eprintln!("org-view: {error}");
            process::exit(1);
        }
    } else if let Some(bench) = args.bench {
        let start = Instant::now();
        for _ in 0..bench {
            let _ = render(&source, width, false);
        }
        eprintln!(
            "{} renders in {:.3} ms",
            bench,
            start.elapsed().as_secs_f64() * 1000.0
        );
    } else if let Err(error) = io::stdout().write_all(
        ViewKind::of(&file)
            .render_preview(
                &source,
                &file,
                width,
                preview_color(
                    args.print,
                    args.plain,
                    io::stdout().is_terminal(),
                    color_forced(),
                ),
            )
            .as_bytes(),
    ) {
        if error.kind() != io::ErrorKind::BrokenPipe {
            eprintln!("failed to write preview: {error}");
            process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        is_view_alias, preview_color, resolve_input_path,
        tui::{InitialTarget, JumpTarget},
        Cli, ViewKind,
    };
    use clap::Parser;
    use std::fs;
    use std::path::Path;

    #[test]
    fn print_is_coloured_only_on_a_terminal() {
        assert!(preview_color(true, false, true, false));
        assert!(!preview_color(true, false, false, false));
        assert!(preview_color(true, false, false, true));
        assert!(!preview_color(true, true, true, true));
        assert!(!preview_color(false, true, true, false));
        assert!(preview_color(false, false, false, false));
    }

    #[test]
    fn standalone_aliases_default_to_the_interactive_viewer() {
        assert!(is_view_alias("/nix/profile/bin/org-view"));
        assert!(is_view_alias("ov"));
        assert!(!is_view_alias("c-org-preview"));
        assert!(Cli::try_parse_from(["ov"]).unwrap().file.is_none());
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
    fn relative_input_paths_become_absolute() {
        let cwd = std::env::current_dir().unwrap();
        let bare = resolve_input_path(Path::new("x.org"), None).unwrap();
        assert_eq!(bare, cwd.join("x.org"));
        assert_eq!(bare.parent(), Some(cwd.as_path()));
        let target = InitialTarget::Jump(JumpTarget::Id("org:lookup-target".into()));
        let found = resolve_input_path(Path::new("tests/fixtures/lookup"), Some(&target)).unwrap();
        assert!(found.is_absolute());
        assert!(found.ends_with("lookup/nested/match.org"));
    }

    #[test]
    fn directory_lookup_verifies_exact_id_and_rejects_duplicates() {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let target = InitialTarget::Jump(JumpTarget::Id("org:lookup-target".into()));
        let found = resolve_input_path(&fixtures.join("lookup"), Some(&target)).unwrap();
        assert!(found.ends_with("lookup/nested/match.org"));
        let archived = InitialTarget::Jump(JumpTarget::Id("org:archive-target".into()));
        let found = resolve_input_path(&fixtures.join("lookup"), Some(&archived)).unwrap();
        assert!(found.ends_with("lookup/nested/archive.org_archive"));
        assert_eq!(ViewKind::of(&found), ViewKind::Org);
        assert!(resolve_input_path(&fixtures.join("lookup"), None).is_err());
        let duplicate = InitialTarget::Jump(JumpTarget::Id("org:duplicate-target".into()));
        assert!(
            resolve_input_path(&fixtures.join("duplicates"), Some(&duplicate))
                .unwrap_err()
                .to_string()
                .contains("more than one file")
        );
    }

    #[test]
    fn directory_lookup_searches_hidden_ignored_and_uppercase_files() {
        let root = std::env::temp_dir().join(format!("ov-id-lookup-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join(".hidden")).unwrap();
        fs::write(root.join(".ignore"), "ignored.org\n").unwrap();
        let entry = |id: &str| format!("* Entry\n:PROPERTIES:\n:ID: {id}\n:END:\n");
        fs::write(root.join("ignored.org"), entry("org:ignored")).unwrap();
        fs::write(root.join(".hidden/note.org"), entry("org:hidden")).unwrap();
        let mut latin1 = entry("org:upper").into_bytes();
        latin1.extend_from_slice(b"caf\xe9\n");
        fs::write(root.join("NOTE.ORG"), latin1).unwrap();
        fs::write(root.join("a.org"), entry("org:twice")).unwrap();
        fs::write(root.join(".hidden/b.org"), entry("org:twice")).unwrap();
        let lookup = |id: &str| {
            resolve_input_path(&root, Some(&InitialTarget::Jump(JumpTarget::Id(id.into()))))
        };
        use std::os::unix::fs::PermissionsExt;
        fs::create_dir_all(root.join("locked")).unwrap();
        fs::set_permissions(root.join("locked"), fs::Permissions::from_mode(0o000)).unwrap();
        assert!(lookup("org:ignored").unwrap().ends_with("ignored.org"));
        fs::set_permissions(root.join("locked"), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(lookup("org:hidden").unwrap().ends_with(".hidden/note.org"));
        assert!(lookup("org:upper").unwrap().ends_with("NOTE.ORG"));
        let duplicate = lookup("org:twice").unwrap_err().to_string();
        assert!(
            duplicate.contains("a.org") && duplicate.contains(".hidden/b.org"),
            "{duplicate}"
        );
        fs::remove_dir_all(root).unwrap();
    }
}
