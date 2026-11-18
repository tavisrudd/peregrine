//! The session result: what a viewing session hands back to the program that
//! started it with `--result-file PATH` (the session's exit intent, its
//! directory and its selections), the `nul` and `jsonl` encodings, and the
//! result file itself (checked and truncated at startup, replaced atomically
//! at exit).
//!
//! `nul`: records end with NUL and fields are separated by tab; the path,
//! when present, is the last field and runs to the end of its record, so it
//! may hold tabs and newlines. `jsonl`: one JSON object per line with the
//! same records, path bytes in base64. Both start with a version header; a
//! caller ignores only `meta.` kinds and rejects a version it does not know.

use base64::{Engine, engine::general_purpose::STANDARD};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// The format version both encodings carry in their header.
pub(crate) const VERSION: u32 = 1;
/// The header record's kind.
const HEADER: &str = "peregrine-result";

/// The encoding of a result file (`--result-format`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, clap::ValueEnum)]
pub(crate) enum Format {
    /// NUL-terminated records of tab-separated fields.
    #[default]
    Nul,
    /// One JSON object per line.
    Jsonl,
}

/// How the session ended, as a hint to the caller.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Intent {
    /// An ordinary exit (`core/exit`).
    Quit,
    /// An exit that asks the caller to change to the session's directory
    /// (`core/session-exit-cd`).
    Cd,
    /// An exit whose result the caller ignores (`core/exit-quietly`, the
    /// launcher's cancel).
    Cancel,
}

impl Intent {
    fn name(self) -> &'static str {
        match self {
            Self::Quit => "quit",
            Self::Cd => "cd",
            Self::Cancel => "cancel",
        }
    }
}

/// One selection as the result carries it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Selection {
    File(PathBuf),
    Directory(PathBuf),
    /// A position inside a file: one-based line, one-based column in
    /// Unicode scalar values, zero-based byte. `stale` when the file changed
    /// since it was selected; the coordinates are then the selected ones.
    Location {
        path: PathBuf,
        line: usize,
        column: usize,
        byte: usize,
        stale: bool,
    },
}

/// A whole session result.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SessionResult {
    pub intent: Intent,
    /// The session's directory; absent with [`Intent::Cancel`], or when it
    /// was no longer a directory at an ordinary exit.
    pub cwd: Option<PathBuf>,
    /// The selections in selection order.
    pub selections: Vec<Selection>,
    /// Selections left out because their file or directory was gone.
    pub dropped: usize,
    /// Whether the one selection is the exit's implicit target (the
    /// focused listing row or the file being read), returned because
    /// nothing was selected, rather than something the user selected.
    pub implicit: bool,
}

impl SessionResult {
    /// A cancel: the header and the intent only.
    pub(crate) fn cancel() -> Self {
        Self {
            intent: Intent::Cancel,
            cwd: None,
            selections: Vec::new(),
            dropped: 0,
            implicit: false,
        }
    }
}

fn path_bytes(path: &Path) -> &[u8] {
    path.as_os_str().as_encoded_bytes()
}

/// Encode `result` in `format`.
pub(crate) fn encode(result: &SessionResult, format: Format) -> Vec<u8> {
    match format {
        Format::Nul => encode_nul(result),
        Format::Jsonl => encode_jsonl(result),
    }
}

fn encode_nul(result: &SessionResult) -> Vec<u8> {
    let mut output = Vec::new();
    let mut record = |fields: &[&[u8]]| {
        for (index, field) in fields.iter().enumerate() {
            if index > 0 {
                output.push(b'\t');
            }
            output.extend_from_slice(field);
        }
        output.push(0);
    };
    record(&[HEADER.as_bytes(), VERSION.to_string().as_bytes()]);
    record(&[b"intent", result.intent.name().as_bytes()]);
    if let Some(cwd) = &result.cwd {
        record(&[b"cwd", path_bytes(cwd)]);
    }
    for selection in &result.selections {
        match selection {
            Selection::File(path) => record(&[b"file", path_bytes(path)]),
            Selection::Directory(path) => record(&[b"directory", path_bytes(path)]),
            Selection::Location {
                path,
                line,
                column,
                byte,
                stale,
            } => {
                let kind: &[u8] = if *stale {
                    b"location-stale"
                } else {
                    b"location"
                };
                record(&[
                    kind,
                    line.to_string().as_bytes(),
                    column.to_string().as_bytes(),
                    byte.to_string().as_bytes(),
                    path_bytes(path),
                ]);
            }
        }
    }
    if result.dropped > 0 {
        record(&[b"meta.dropped", result.dropped.to_string().as_bytes()]);
    }
    if result.implicit {
        record(&[b"meta.implicit", b"1"]);
    }
    output
}

/// A JSON record for `kind` with `path`'s exact bytes, and its text when it
/// is UTF-8.
fn json_path_record(kind: &str, path: &Path) -> serde_json::Value {
    let mut record = serde_json::json!({
        "kind": kind,
        "path_bytes_base64": STANDARD.encode(path_bytes(path)),
    });
    if let Some(text) = path.to_str() {
        record["path"] = text.into();
    }
    record
}

fn encode_jsonl(result: &SessionResult) -> Vec<u8> {
    let mut records = vec![
        serde_json::json!({ "kind": HEADER, "version": VERSION }),
        serde_json::json!({ "kind": "intent", "intent": result.intent.name() }),
    ];
    if let Some(cwd) = &result.cwd {
        records.push(json_path_record("cwd", cwd));
    }
    for selection in &result.selections {
        records.push(match selection {
            Selection::File(path) => json_path_record("file", path),
            Selection::Directory(path) => json_path_record("directory", path),
            Selection::Location {
                path,
                line,
                column,
                byte,
                stale,
            } => {
                let mut record = json_path_record("location", path);
                record["line"] = (*line).into();
                record["column"] = (*column).into();
                record["byte"] = (*byte).into();
                record["column_unit"] = "unicode-scalar".into();
                record["stale"] = (*stale).into();
                record
            }
        });
    }
    if result.dropped > 0 {
        records.push(serde_json::json!({ "kind": "meta.dropped", "count": result.dropped }));
    }
    if result.implicit {
        records.push(serde_json::json!({ "kind": "meta.implicit" }));
    }
    let mut output = Vec::new();
    for record in records {
        serde_json::to_writer(&mut output, &record).expect("JSON values serialize");
        output.push(b'\n');
    }
    output
}

/// Decode a result file as a caller would (the tmux popup does): check the
/// header and its version, skip `meta.` kinds it does not know, reject other
/// unknown kinds.
pub(crate) fn decode(bytes: &[u8], format: Format) -> Result<SessionResult, String> {
    let records = match format {
        Format::Nul => decode_nul(bytes)?,
        Format::Jsonl => decode_jsonl(bytes)?,
    };
    let mut records = records.into_iter();
    match records.next() {
        Some(Decoded::Header(version)) if version == VERSION => {}
        Some(Decoded::Header(version)) => return Err(format!("unknown version {version}")),
        _ => return Err("missing header".to_owned()),
    }
    let Some(Decoded::Intent(intent)) = records.next() else {
        return Err("missing intent".to_owned());
    };
    let mut result = SessionResult {
        intent,
        cwd: None,
        selections: Vec::new(),
        dropped: 0,
        implicit: false,
    };
    for record in records {
        match record {
            Decoded::Cwd(path) if result.cwd.is_none() && result.selections.is_empty() => {
                result.cwd = Some(path);
            }
            Decoded::Selection(selection) => result.selections.push(selection),
            Decoded::Dropped(count) => result.dropped = count,
            Decoded::Implicit => result.implicit = true,
            Decoded::Meta => {}
            _ => return Err("record out of order".to_owned()),
        }
    }
    Ok(result)
}

enum Decoded {
    Header(u32),
    Intent(Intent),
    Cwd(PathBuf),
    Selection(Selection),
    Dropped(usize),
    Implicit,
    Meta,
}

fn decode_intent(name: &[u8]) -> Result<Intent, String> {
    Ok(match name {
        b"quit" => Intent::Quit,
        b"cd" => Intent::Cd,
        b"cancel" => Intent::Cancel,
        _ => return Err("unknown intent".to_owned()),
    })
}

fn os_path(bytes: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    PathBuf::from(std::ffi::OsStr::from_bytes(bytes))
}

fn number(bytes: &[u8]) -> Result<usize, String> {
    std::str::from_utf8(bytes)
        .ok()
        .and_then(|text| text.parse().ok())
        .ok_or_else(|| "bad number".to_owned())
}

/// Split each NUL-terminated record by kind, peeling fields off the front
/// so the path keeps every byte to the end of its record.
fn decode_nul(bytes: &[u8]) -> Result<Vec<Decoded>, String> {
    let body = bytes
        .strip_suffix(b"\0")
        .ok_or("records must end with NUL")?;
    let mut records = Vec::new();
    for record in body.split(|byte| *byte == 0) {
        let peel = |rest: &mut &[u8]| -> Result<Vec<u8>, String> {
            let split = rest
                .iter()
                .position(|byte| *byte == b'\t')
                .ok_or("missing field")?;
            let field = rest[..split].to_vec();
            *rest = &rest[split + 1..];
            Ok(field)
        };
        let mut rest = record;
        let kind = peel(&mut rest)?;
        records.push(match kind.as_slice() {
            b"peregrine-result" => Decoded::Header(number(rest)? as u32),
            b"intent" => Decoded::Intent(decode_intent(rest)?),
            b"cwd" => Decoded::Cwd(os_path(rest)),
            b"file" => Decoded::Selection(Selection::File(os_path(rest))),
            b"directory" => Decoded::Selection(Selection::Directory(os_path(rest))),
            b"location" | b"location-stale" => {
                let line = number(&peel(&mut rest)?)?;
                let column = number(&peel(&mut rest)?)?;
                let byte = number(&peel(&mut rest)?)?;
                Decoded::Selection(Selection::Location {
                    path: os_path(rest),
                    line,
                    column,
                    byte,
                    stale: kind == b"location-stale",
                })
            }
            b"meta.dropped" => Decoded::Dropped(number(rest)?),
            b"meta.implicit" => Decoded::Implicit,
            kind if kind.starts_with(b"meta.") => Decoded::Meta,
            _ => return Err("unknown record kind".to_owned()),
        });
    }
    Ok(records)
}

fn decode_jsonl(bytes: &[u8]) -> Result<Vec<Decoded>, String> {
    let text = std::str::from_utf8(bytes).map_err(|error| error.to_string())?;
    let mut records = Vec::new();
    for line in text
        .strip_suffix('\n')
        .ok_or("missing final newline")?
        .split('\n')
    {
        let value: serde_json::Value =
            serde_json::from_str(line).map_err(|error| error.to_string())?;
        let kind = value["kind"].as_str().ok_or("missing kind")?;
        let path = || -> Result<PathBuf, String> {
            let raw = STANDARD
                .decode(value["path_bytes_base64"].as_str().ok_or("missing path")?)
                .map_err(|error| error.to_string())?;
            if let Some(text) = value["path"].as_str()
                && text.as_bytes() != raw
            {
                return Err("path disagrees with its bytes".to_owned());
            }
            Ok(os_path(&raw))
        };
        let coordinate = |name: &str| -> Result<usize, String> {
            value[name]
                .as_u64()
                .map(|value| value as usize)
                .ok_or_else(|| format!("missing {name}"))
        };
        records.push(match kind {
            HEADER => Decoded::Header(coordinate("version")? as u32),
            "intent" => Decoded::Intent(decode_intent(
                value["intent"].as_str().ok_or("missing intent")?.as_bytes(),
            )?),
            "cwd" => Decoded::Cwd(path()?),
            "file" => Decoded::Selection(Selection::File(path()?)),
            "directory" => Decoded::Selection(Selection::Directory(path()?)),
            "location" => {
                if value["column_unit"] != "unicode-scalar" {
                    return Err("unknown column unit".to_owned());
                }
                Decoded::Selection(Selection::Location {
                    path: path()?,
                    line: coordinate("line")?,
                    column: coordinate("column")?,
                    byte: coordinate("byte")?,
                    stale: value["stale"].as_bool().ok_or("missing stale")?,
                })
            }
            "meta.dropped" => Decoded::Dropped(coordinate("count")?),
            "meta.implicit" => Decoded::Implicit,
            kind if kind.starts_with("meta.") => Decoded::Meta,
            _ => return Err("unknown record kind".to_owned()),
        });
    }
    Ok(records)
}

/// The file a session writes its result to (`--result-file`).
#[derive(Debug)]
pub(crate) struct ResultFile {
    path: PathBuf,
    format: Format,
}

impl ResultFile {
    /// Check `path` and truncate it, so a reused path never returns an
    /// older session's result. It must be a regular file or absent, in an
    /// existing directory; a symbolic link, FIFO, device or directory is
    /// refused.
    pub(crate) fn open(path: PathBuf, format: Format) -> Result<Self, String> {
        let shown = path.display();
        match std::fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_file() => {
                truncate(&path).map_err(|error| format!("--result-file {shown}: {error}"))?;
            }
            Ok(_) => {
                return Err(format!(
                    "--result-file {shown} must be a regular file or absent"
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if !directory_of(&path).is_dir() {
                    return Err(format!(
                        "--result-file {shown}: its directory does not exist"
                    ));
                }
            }
            Err(error) => return Err(format!("--result-file {shown}: {error}")),
        }
        Ok(Self { path, format })
    }

    /// Write `result`: a sibling temporary file (random name, created
    /// exclusively with mode 0600) is written, synced and renamed over the
    /// path, so a reader sees either nothing or the whole result.
    pub(crate) fn write(&self, result: &SessionResult) -> io::Result<()> {
        let bytes = encode(result, self.format);
        let directory = directory_of(&self.path);
        let name = self
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let prefix = format!(".{name}.");
        let mut builder = tempfile::Builder::new();
        builder.prefix(&prefix).suffix(".tmp");
        #[cfg(unix)]
        builder.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600));
        let mut temporary = builder.tempfile_in(directory)?;
        temporary.write_all(&bytes)?;
        temporary.as_file().sync_all()?;
        temporary.persist(&self.path).map_err(|error| error.error)?;
        // The rename is durable once the directory is synced; a failure here
        // leaves a complete file in place, so it is not reported.
        if let Ok(directory) = std::fs::File::open(directory) {
            let _ = directory.sync_all();
        }
        Ok(())
    }
}

/// Truncate a regular file without following a symbolic link swapped in
/// since it was checked.
fn truncate(path: &Path) -> io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NOFOLLOW);
    options.open(path).map(drop)
}

fn directory_of(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

#[cfg(test)]
mod tests;
