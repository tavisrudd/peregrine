//! Native tmux popup adapter. The popup runs a viewer session that writes its
//! result file; the captured pane owns delivery.
mod text;

use crate::session_result::{self, SessionResult};
use crate::worker::{WorkerJob, WorkerPermit};
use clap::Parser;
use std::{
    env, fs,
    io::Read,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

const COMMAND_LIMIT: Duration = Duration::from_secs(5);
const STATE_BYTES: usize = 64 * 1024;
/// The largest result file read back. Any result near it already exceeds the
/// pane insertion limit, so a larger one is refused rather than decoded.
const RESULT_BYTES: usize = 4 * 1024 * 1024;

#[derive(Parser)]
#[command(
    name = "pere tmux-pick",
    bin_name = "pere tmux-pick",
    about = "Run a viewer session in a tmux popup and insert its selections into the captured pane without Enter"
)]
pub(crate) struct Args {
    /// Exact target pane ID (default: the invoking pane)
    #[arg(long)]
    pane: Option<String>,
    /// Application-aware session directory (default: the target pane directory)
    #[arg(long)]
    cwd: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct State {
    mode: String,
    x: usize,
    y: i64,
    line: String,
    tty: String,
}

/// What the launcher captured before the popup opened: the pane, its
/// snapshot, the session directory and the partial word the insertion
/// replaces.
struct Context {
    pane: String,
    state: State,
    cwd: String,
    token: String,
    at: bool,
}

fn valid_pane(pane: &str) -> bool {
    pane.strip_prefix('%')
        .is_some_and(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()))
}

fn tmux(permit: &WorkerPermit, args: &[&str]) -> Result<String, String> {
    let output = permit
        .run_bounded(
            Command::new("tmux").args(args),
            COMMAND_LIMIT,
            STATE_BYTES,
            STATE_BYTES,
        )
        .map_err(|error| error.to_string())?;
    if !output.success() {
        return Err(format!(
            "tmux failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    String::from_utf8(output.stdout)
        .map(|text| text.trim_end_matches('\n').to_owned())
        .map_err(|error| error.to_string())
}

struct Capture {
    state: State,
    cwd: String,
    columns: usize,
}
fn pane_state(pane: &str, permit: &WorkerPermit) -> Result<Capture, String> {
    let info = tmux(
        permit,
        &[
            "display-message",
            "-p",
            "-t",
            pane,
            "#{pane_id}\t#{pane_mode}\t#{cursor_x}\t#{cursor_y}\t#{pane_tty}\t#{client_width}\t#{pane_current_path}",
        ],
    )?;
    let fields: Vec<_> = info.splitn(7, '\t').collect();
    if fields.len() != 7 || fields[0] != pane {
        return Err("target pane changed".to_owned());
    }
    let mut x = fields[2]
        .parse::<usize>()
        .map_err(|error| error.to_string())?;
    let mut y = fields[3]
        .parse::<i64>()
        .map_err(|error| error.to_string())?;
    if fields[1] == "copy-mode" {
        let copy = tmux(
            permit,
            &[
                "display-message",
                "-p",
                "-t",
                pane,
                "#{copy_cursor_x}\t#{copy_cursor_y}\t#{scroll_position}",
            ],
        )?;
        let numbers = copy
            .split('\t')
            .map(str::parse::<i64>)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| error.to_string())?;
        if numbers.len() != 3 {
            return Err("invalid copy-mode cursor".to_owned());
        }
        x = usize::try_from(numbers[0]).map_err(|error| error.to_string())?;
        y = numbers[1]
            .checked_sub(numbers[2])
            .ok_or("invalid copy-mode offset")?;
    }
    let line = tmux(
        permit,
        &[
            "capture-pane",
            "-p",
            "-t",
            pane,
            "-S",
            &y.to_string(),
            "-E",
            &y.to_string(),
        ],
    )?;
    Ok(Capture {
        state: State {
            mode: fields[1].to_owned(),
            x,
            y,
            line,
            tty: fields[4].to_owned(),
        },
        columns: fields[5]
            .parse::<usize>()
            .map_err(|error| error.to_string())?,
        cwd: fields[6].to_owned(),
    })
}

fn ai_prompt(tty: &str, permit: &WorkerPermit) -> Result<bool, String> {
    let result = permit.run_bounded(
        Command::new("ps").args(["-t", tty, "-o", "comm=,args="]),
        COMMAND_LIMIT,
        1024 * 1024,
        STATE_BYTES,
    );
    Ok(crate::worker::ProcessOutput::optional(result)
        .map_err(|error| error.to_string())?
        .is_some_and(|output| {
            let processes = String::from_utf8_lossy(&output.stdout).to_lowercase();
            ["claude", "codex", "gemini"]
                .iter()
                .any(|name| processes.contains(name))
        }))
}

/// The popup's shell command: a viewer session writing its result to
/// `result`, opened on the seed: a listing on its root with its query, or a
/// file at its location (`FILE:LINE:COLUMN`).
fn session_command(executable: &str, result: &str, seed: &text::Seed) -> Result<String, String> {
    let mut words = vec![
        text::quote(executable),
        "--result-file".to_owned(),
        text::quote(result),
    ];
    let target = match seed {
        text::Seed::Listing { root, query } => {
            if !query.is_empty() {
                // One word, so a query that starts with `-` is never read as a flag.
                words.push(text::quote(&format!("--search={query}")));
            }
            root.to_str()
                .ok_or("session directory requires UTF-8")?
                .to_owned()
        }
        text::Seed::Location(location) => format!(
            "{}:{}:{}",
            location
                .path
                .to_str()
                .ok_or("seed file path requires UTF-8")?,
            location.line,
            location.column
        ),
    };
    words.extend(["--".to_owned(), text::quote(&target)]);
    if words.iter().any(|word| word.chars().any(char::is_control)) {
        return Err("popup command cannot carry control characters".to_owned());
    }
    Ok(words.join(" "))
}

fn popup(args: Args, permit: &WorkerPermit) -> Result<i32, String> {
    let pane = match args.pane {
        Some(pane) => pane,
        None => tmux(permit, &["display-message", "-p", "#{pane_id}"])?,
    };
    if !valid_pane(&pane) {
        return Err("an explicit tmux pane ID is required".to_owned());
    }
    let captured = pane_state(&pane, permit)?;
    if !matches!(captured.state.mode.as_str(), "" | "copy-mode") {
        return Err("unsupported target pane mode".to_owned());
    }
    let cwd = args.cwd.unwrap_or_else(|| captured.cwd.into());
    let cwd = if cwd.is_absolute() {
        cwd
    } else {
        env::current_dir()
            .map_err(|error| error.to_string())?
            .join(cwd)
    };
    let cwd = cwd
        .to_str()
        .ok_or("popup directory requires UTF-8")?
        .to_owned();
    let token =
        text::path_token(text::text_before(&captured.state.line, captured.state.x)?).to_owned();
    let at = token.starts_with('@') || ai_prompt(&captured.state.tty, permit)?;
    let context = Context {
        pane,
        state: captured.state,
        cwd,
        token,
        at,
    };
    // A private directory (mode 0700) holds the result file; dropping it
    // removes both.
    let mut scratch = tempfile::Builder::new();
    scratch.prefix("pere-tmux-");
    #[cfg(unix)]
    scratch.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700));
    let scratch = scratch.tempdir().map_err(|error| error.to_string())?;
    let result = scratch.path().join("result");
    let seed = text::seed(Path::new(&context.cwd), &context.token);
    let executable = env::current_exe().map_err(|error| error.to_string())?;
    let command = session_command(
        executable.to_str().ok_or("launcher path requires UTF-8")?,
        result.to_str().ok_or("temporary path requires UTF-8")?,
        &seed,
    )?;
    let size = if captured.columns < 220 {
        "100%"
    } else {
        "90%"
    };
    let output = permit
        .run_awaiting(
            Command::new("tmux").args([
                "display-popup",
                // A rounded frame around the popup; its top edge carries the title.
                "-b",
                "rounded",
                "-E",
                "-w",
                size,
                "-h",
                size,
                "-d",
                &context.cwd,
                "-T",
                "Insert file(s)",
                &command,
            ]),
            STATE_BYTES,
            STATE_BYTES,
        )
        .map_err(|error| error.to_string())?;
    if !output.stderr.is_empty() {
        eprint!("{}", String::from_utf8_lossy(&output.stderr));
    }
    // The file is trusted only after a successful session.
    match output.code() {
        Some(0) => {}
        Some(code) => {
            return Err(format!(
                "session ended with status {code}; nothing inserted"
            ));
        }
        None => return Err("session was killed; nothing inserted".to_owned()),
    }
    let decoded = read_result(&result)?;
    match text::result_words(&decoded, &context.cwd, context.at)? {
        Some(words) => deliver(&context, &words, permit),
        None => Ok(0),
    }
}

fn read_result(path: &Path) -> Result<SessionResult, String> {
    let file = fs::File::open(path).map_err(|error| error.to_string())?;
    let mut bytes = Vec::new();
    file.take((RESULT_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() > RESULT_BYTES {
        return Err("session result exceeds the byte limit".to_owned());
    }
    session_result::decode(&bytes, session_result::Format::Nul)
        .map_err(|error| format!("invalid session result: {error}"))
}

/// The tmux command that inserts `words` into the captured pane in `mode`:
/// leave copy-mode, or erase the partial word the session was seeded from,
/// then paste the words as one bracketed paste without Enter.
fn insertion_commands(context: &Context, mode: &str, words: &str) -> Result<Vec<String>, String> {
    let mut commands = Vec::<String>::new();
    match mode {
        "copy-mode" => commands.extend([
            "send-keys".to_owned(),
            "-t".to_owned(),
            context.pane.clone(),
            "-X".to_owned(),
            "cancel".to_owned(),
            ";".to_owned(),
        ]),
        "" if !context.token.is_empty() => {
            commands.extend([
                "send-keys".to_owned(),
                "-t".to_owned(),
                context.pane.clone(),
            ]);
            commands.extend(context.token.chars().map(|_| "BSpace".to_owned()));
            commands.push(";".to_owned());
        }
        "" => {}
        _ => return Err("unsupported target pane mode".to_owned()),
    }
    commands.extend(
        [
            "send-keys",
            "-t",
            &context.pane,
            "-H",
            "1b",
            "5b",
            "32",
            "30",
            "30",
            "7e",
            ";",
            "send-keys",
            "-t",
            &context.pane,
            "-l",
            "--",
            words,
            ";",
            "send-keys",
            "-t",
            &context.pane,
            "-H",
            "1b",
            "5b",
            "32",
            "30",
            "31",
            "7e",
        ]
        .map(str::to_owned),
    );
    Ok(commands)
}

fn deliver(context: &Context, words: &str, permit: &WorkerPermit) -> Result<i32, String> {
    let current = pane_state(&context.pane, permit)?.state;
    if current != context.state {
        return Err("target pane changed while the session was open; nothing inserted".to_owned());
    }
    let commands = insertion_commands(context, &current.mode, words)?;
    tmux(
        permit,
        &commands.iter().map(String::as_str).collect::<Vec<_>>(),
    )?;
    Ok(0)
}

pub(crate) fn run(args: Args) -> Result<i32, String> {
    WorkerJob::spawn_service("tmux-popup", move |permit| popup(args, permit)).wait_result()
}

#[cfg(test)]
mod tests;
