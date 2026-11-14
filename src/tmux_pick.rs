//! Native tmux popup adapter. The popup owns picking; the captured pane owns delivery.
mod text;

use crate::pick::{self, Outcome, PickResult};
use crate::worker::{WorkerJob, WorkerPermit};
use clap::Parser;
use serde::{Deserialize, Serialize};
use std::{
    env, fs,
    io::Read,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

const COMMAND_LIMIT: Duration = Duration::from_secs(5);
const STATE_BYTES: usize = 64 * 1024;

#[derive(Parser)]
#[command(
    name = "pere tmux-pick",
    bin_name = "pere tmux-pick",
    about = "Pick paths in a tmux popup and insert them into the captured pane without Enter"
)]
pub(crate) struct Args {
    /// Exact target pane ID (default: the invoking pane)
    #[arg(long)]
    pane: Option<String>,
    /// Application-aware picker directory (default: the target pane directory)
    #[arg(long)]
    cwd: Option<PathBuf>,
    #[arg(long, hide = true, conflicts_with_all = ["pane", "cwd"])]
    inside: Option<PathBuf>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
struct State {
    mode: String,
    x: usize,
    y: i64,
    line: String,
    tty: String,
}
#[derive(Deserialize, Serialize)]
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

fn open_popup(args: Args, permit: &WorkerPermit) -> Result<i32, String> {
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
        cwd: cwd.clone(),
        token,
        at,
    };
    let scratch = tempfile::Builder::new()
        .prefix("pere-tmux-")
        .tempdir()
        .map_err(|error| error.to_string())?;
    let path = scratch.path().join("context.json");
    fs::write(
        &path,
        serde_json::to_vec(&context).map_err(|error| error.to_string())?,
    )
    .map_err(|error| error.to_string())?;
    let executable = env::current_exe().map_err(|error| error.to_string())?;
    let command = format!(
        "{} tmux-pick --inside {}",
        text::quote(executable.to_str().ok_or("launcher path requires UTF-8")?),
        text::quote(path.to_str().ok_or("temporary path requires UTF-8")?)
    );
    let size = if captured.columns < 220 {
        "100%"
    } else {
        "90%"
    };
    let output = permit
        .run_awaiting(
            Command::new("tmux").args([
                "display-popup",
                "-B",
                "-E",
                "-w",
                size,
                "-h",
                size,
                "-d",
                &cwd,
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
    Ok(output.code().unwrap_or(2))
}

fn read_context(path: &Path, permit: &WorkerPermit) -> Result<Context, String> {
    let file = fs::File::open(path).map_err(|error| error.to_string())?;
    let mut bytes = Vec::new();
    file.take((STATE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() > STATE_BYTES {
        return Err("popup context exceeds the byte limit".to_owned());
    }
    let context: Context = serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
    if !valid_pane(&context.pane) || !Path::new(&context.cwd).is_absolute() {
        return Err("invalid popup context".to_owned());
    }
    pane_state(&context.pane, permit)?;
    Ok(context)
}

pub(crate) struct Request {
    pub(crate) cwd: PathBuf,
    pub(crate) root: PathBuf,
    pub(crate) query: String,
    pub(crate) resume: String,
}
impl Request {
    fn new(context: &Context) -> Self {
        let (root, query) = text::picker_seed(Path::new(&context.cwd), &context.token);
        Self {
            cwd: context.cwd.clone().into(),
            root,
            query,
            resume: text::expanded_seed(&context.token),
        }
    }
    pub(crate) fn arguments(&self) -> Vec<std::ffi::OsString> {
        let mut args = vec![
            "pick".into(),
            self.root.as_os_str().to_owned(),
            "--format".into(),
            "jsonl".into(),
            "--types".into(),
            "file,directory,location".into(),
            "--query".into(),
            self.query.clone().into(),
        ];
        if !self.resume.is_empty() {
            args.extend(["--resume".into(), self.resume.clone().into()]);
        }
        args
    }
}

fn external_pick(
    command: std::ffi::OsString,
    request: Request,
    permit: &WorkerPermit,
) -> Result<Option<Vec<PickResult>>, String> {
    let output = permit
        .run_awaiting(
            Command::new(command)
                .args(request.arguments())
                .current_dir(request.cwd),
            pick::protocol::MAX_BYTES,
            STATE_BYTES,
        )
        .map_err(|error| error.to_string())?;
    match output.code() {
        Some(0) => pick::protocol::decode(&output.stdout).map(Some),
        Some(1) => Ok(None),
        _ => Err(format!(
            "picker failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )),
    }
}

fn deliver(
    context: Context,
    results: Vec<PickResult>,
    permit: &WorkerPermit,
) -> Result<i32, String> {
    let words = text::paste_words(&results, &context.cwd, context.at)?;
    let current = pane_state(&context.pane, permit)?.state;
    if current != context.state {
        return Err("target pane changed while picking; nothing inserted".to_owned());
    }
    let mut commands = Vec::<String>::new();
    match current.mode.as_str() {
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
            &words,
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
    tmux(
        permit,
        &commands.iter().map(String::as_str).collect::<Vec<_>>(),
    )?;
    Ok(0)
}

pub(crate) fn run(
    args: Args,
    picker: impl FnOnce(Request) -> Result<Outcome, String>,
) -> Result<i32, String> {
    let Some(path) = args.inside else {
        return WorkerJob::spawn_service("tmux-popup", move |permit| open_popup(args, permit))
            .wait_result();
    };
    let (context, request) = WorkerJob::spawn("tmux-context", move |permit| {
        let context = read_context(&path, permit)?;
        let request = Request::new(&context);
        Ok((context, request))
    })
    .wait_result()?;
    let results = if let Some(command) =
        env::var_os("PERE_PICK_COMMAND").filter(|command| !command.is_empty())
    {
        WorkerJob::spawn_service("tmux-pick", move |permit| {
            external_pick(command, request, permit)
        })
        .wait_result()?
    } else {
        match picker(request)? {
            Outcome::Accepted(accepted) => Some(accepted.results),
            Outcome::Cancelled => None,
        }
    };
    match results {
        None => Ok(0),
        Some(results) => WorkerJob::spawn("tmux-insert", move |permit| {
            deliver(context, results, permit)
        })
        .wait_result(),
    }
}
