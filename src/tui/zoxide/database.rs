//! Bounded, read-only zoxide snapshots. All acquisition runs on the owning worker.
use crate::event_trace::{self, AttributeValue};
use crate::worker::WorkerPermit;
use glob::Pattern;
use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[cfg(test)]
#[path = "probe_profile.rs"]
mod probe_profile;

const DATABASE_BYTES: usize = 32 * 1024 * 1024;
const RECORD_LIMIT: usize = 65_536;
pub(super) const CHOICE_LIMIT: usize = 4096;
// One extra eligible path proves the choice limit was exceeded.
const CHOICE_LOOKAHEAD: usize = CHOICE_LIMIT + 1;
const OUTPUT_BYTES: usize = 8 * 1024 * 1024;
const PROCESS_LIMIT: Duration = Duration::from_secs(5);
// These inputs are captured at startup, including absence. The process must
// not acquire a different source policy after the session was created.
const ENVIRONMENT: [&str; 12] = [
    "_ZO_DATA_DIR",
    "_ZO_RESOLVE_SYMLINKS",
    "_ZO_MAXAGE",
    "_ZO_EXCLUDE_DIRS",
    "_ZO_ECHO",
    "HOME",
    "XDG_DATA_HOME",
    "LOCALAPPDATA",
    "USERPROFILE",
    "PATH",
    "SYSTEMROOT",
    "PATHEXT",
];

/// The zoxide source policy. Startup captures only raw environment values and
/// the working directory; the policy derived from them (data directory, home
/// fallback, compiled exclusions) is built once on the first loading worker.
pub(in crate::tui) struct Settings {
    environment: [Option<OsString>; ENVIRONMENT.len()],
    startup_root: Option<PathBuf>,
    executable: OsString,
    policy: OnceLock<Policy>,
}
struct Policy {
    data_dir: Option<PathBuf>,
    exclude: Result<Vec<Pattern>, String>,
}

impl Settings {
    pub(in crate::tui) fn from_environment(
        mut var: impl FnMut(&str) -> Option<OsString>,
        startup_root: Option<PathBuf>,
    ) -> Self {
        Self {
            environment: std::array::from_fn(|index| var(ENVIRONMENT[index])),
            startup_root,
            executable: "zoxide".into(),
            policy: OnceLock::new(),
        }
    }

    #[cfg(test)]
    pub(in crate::tui) fn capture() -> Self {
        Self::from_environment(|name| std::env::var_os(name), std::env::current_dir().ok())
    }

    fn policy(&self) -> &Policy {
        self.policy
            .get_or_init(|| Policy::derive(&self.environment, account_home))
    }

    /// Read from the raw capture, so acceptance on the UI thread derives nothing.
    pub(super) fn resolve_symlinks(&self) -> bool {
        self.environment[1]
            .as_deref()
            .is_some_and(|value| value == "1")
    }

    #[cfg(test)]
    pub(in crate::tui) fn empty() -> Self {
        Self {
            environment: std::array::from_fn(|_| None),
            startup_root: None,
            executable: "zoxide".into(),
            policy: OnceLock::from(Policy {
                data_dir: None,
                exclude: Ok(Vec::new()),
            }),
        }
    }

    #[cfg(test)]
    fn policy_mut(&mut self) -> &mut Policy {
        self.policy();
        self.policy.get_mut().expect("initialized policy")
    }
    pub(in crate::tui) fn load(&self, permit: &WorkerPermit) -> Result<Vec<PathBuf>, String> {
        permit.check()?;
        let policy = self.policy();
        let data_dir = policy
            .data_dir
            .as_ref()
            .ok_or("Zoxide data directory unavailable; set _ZO_DATA_DIR")?;
        let data_dir = if data_dir.is_absolute() {
            data_dir.clone()
        } else {
            self.startup_root
                .as_deref()
                .ok_or("Zoxide startup directory unavailable for relative _ZO_DATA_DIR")?
                .join(data_dir)
        };
        let text = data_dir.join("db.txt");
        let binary = data_dir.join("db.zo");
        let (has_text, has_binary) = permit.trace_stage("zoxide-database-probe", || {
            Ok((present(&text)?, present(&binary)?))
        })?;
        let (path, format) = match (has_text, has_binary) {
            (true, true) => {
                return self.fallback(Reason::AmbiguousDatabases, permit);
            }
            (true, false) => (text, Format::Text),
            (false, true) => (binary, Format::Binary),
            (false, false) => return Err("No zoxide history found".to_owned()),
        };
        // The pinned text reader assumes an absolute data directory; zoxide
        // itself resolves a relative one from the captured startup directory.
        if matches!(format, Format::Text)
            && !policy
                .data_dir
                .as_ref()
                .is_some_and(|path| path.is_absolute())
        {
            return self.fallback(Reason::RelativeTextDirectory, permit);
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| "Zoxide clock precedes the Unix epoch")?
            .as_secs();
        let bytes = permit.trace_stage("zoxide-database-read", || read(&path, permit))?;
        let mut retry = None;
        let decoded = permit.trace_stage("zoxide-database-decode", || {
            event_trace::attribute("ov.zoxide.backend", AttributeValue::Text(format.name()));
            event_trace::attribute(
                "ov.zoxide.database_bytes",
                AttributeValue::U64(bytes.len() as u64),
            );
            match decode(bytes, format, permit) {
                Ok(decoded) => {
                    event_trace::attribute(
                        "ov.zoxide.records",
                        AttributeValue::U64(decoded.records.len() as u64),
                    );
                    event_trace::attribute(
                        "ov.zoxide.decoded_capacity_bytes",
                        AttributeValue::U64(
                            (decoded.text.capacity()
                                + decoded.records.capacity() * std::mem::size_of::<Record>())
                                as u64,
                        ),
                    );
                    Ok(decoded)
                }
                Err(Error::Retry(reason)) => {
                    retry = Some(reason);
                    Err(format!("Zoxide database {}", reason.name()))
                }
                Err(Error::Failure(message)) => Err(message),
            }
        });
        let decoded = match (decoded, retry) {
            (Ok(decoded), _) => decoded,
            (Err(_), Some(reason)) => {
                return self.fallback(reason, permit);
            }
            (Err(error), None) => return Err(error),
        };
        let exclude = policy.exclude.as_ref().map_err(Clone::clone)?.as_slice();
        let mut ranked =
            permit.trace_stage("zoxide-database-rank", || decoded.rank(now, permit))?;
        if !exclude.is_empty() {
            permit.trace_stage("zoxide-database-exclude", || {
                decoded.exclude(&mut ranked, exclude, permit)
            })?;
        }
        permit.trace_stage("zoxide-database-existence", || {
            decoded.eligible(&ranked, self.resolve_symlinks(), permit)
        })
    }

    fn fallback(&self, reason: Reason, permit: &WorkerPermit) -> Result<Vec<PathBuf>, String> {
        permit.trace_stage("zoxide-process-fallback", || {
            event_trace::attribute("ov.zoxide.backend", AttributeValue::Text("process"));
            event_trace::attribute(
                "ov.zoxide.fallback_reason",
                AttributeValue::Text(reason.name()),
            );
            permit.check()?;
            let mut command = std::process::Command::new(&self.executable);
            command.args(["query", "--list"]);
            // Relative legacy data paths use their captured startup base.
            // Absolute paths do not depend on the continued existence of that cwd.
            let data_dir = self.policy().data_dir.as_ref();
            if data_dir.is_some_and(|path| path.is_relative()) {
                command.current_dir(
                    self.startup_root
                        .as_deref()
                        .ok_or("Zoxide startup directory unavailable for relative _ZO_DATA_DIR")?,
                );
            }
            for (key, value) in ENVIRONMENT.iter().zip(&self.environment) {
                if let Some(value) = value {
                    command.env(key, value);
                } else {
                    command.env_remove(key);
                }
            }
            // Native and process readers share the captured data-directory setting.
            // Navigation changes no process cwd; absolute paths need no chdir.
            if let Some(data_dir) = data_dir {
                command.env("_ZO_DATA_DIR", data_dir);
            }
            let result = (|| {
                let output = permit
                    .run_bounded(&mut command, PROCESS_LIMIT, OUTPUT_BYTES, 16 * 1024)
                    .map_err(|error| error.to_string())?;
                permit.check()?;
                event_trace::attribute(
                    "ov.zoxide.output_bytes",
                    AttributeValue::U64(output.stdout.len() as u64),
                );
                if !output.success() {
                    let message = String::from_utf8_lossy(&output.stderr);
                    return Err(if message.trim().is_empty() {
                        "query failed or exceeded its output/time limit".to_owned()
                    } else {
                        ov_text::sanitize_label_owned(message.trim().to_owned())
                    });
                }
                ordered_output(&output.stdout, permit)
            })();
            result.map_err(|error| {
                let error = ov_text::sanitize_label_owned(error);
                format!("Zoxide fallback ({}) failed: {error}", reason.name())
            })
        })
    }
}

impl Policy {
    /// `account_home` resolves the account's home directory when HOME is unset.
    fn derive(
        environment: &[Option<OsString>; ENVIRONMENT.len()],
        account_home: impl FnOnce() -> Option<PathBuf>,
    ) -> Self {
        let home = home(environment, account_home);
        let data_dir = environment[0].as_ref().map(PathBuf::from).or_else(|| {
            #[cfg(target_os = "macos")]
            let local = home
                .as_ref()
                .map(|home| home.join("Library/Application Support"));
            #[cfg(windows)]
            let local = environment[7].as_ref().map(PathBuf::from);
            #[cfg(all(unix, not(target_os = "macos")))]
            let local = environment[6]
                .as_ref()
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .or_else(|| home.as_ref().map(|home| home.join(".local/share")));
            #[cfg(not(any(unix, windows)))]
            let local: Option<PathBuf> = None;
            local.map(|directory| directory.join("zoxide"))
        });
        Self {
            data_dir,
            exclude: compile_excludes(environment[3].as_deref(), home.as_deref()),
        }
    }
}

fn home(
    environment: &[Option<OsString>; ENVIRONMENT.len()],
    account_home: impl FnOnce() -> Option<PathBuf>,
) -> Option<PathBuf> {
    environment[5]
        .as_ref()
        .filter(|value| !value.is_empty())
        .or_else(|| cfg!(windows).then_some(environment[8].as_ref()).flatten())
        .map(PathBuf::from)
        .or_else(account_home)
}

/// The account's home directory from the password database, as zoxide's home
/// lookup uses when HOME is unset or empty.
#[cfg(unix)]
fn account_home() -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let mut buffer = vec![0 as libc::c_char; 4096];
    loop {
        // SAFETY: an all-zero passwd is a valid out-parameter of plain pointers
        // and integers; getpwuid_r fills it with pointers into `buffer`.
        let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
        let mut found = std::ptr::null_mut();
        // SAFETY: every pointer is valid for the call and `buffer.len()` is its
        // exact capacity. getpwuid_r is the reentrant form.
        let status = unsafe {
            libc::getpwuid_r(
                libc::getuid(),
                &mut entry,
                buffer.as_mut_ptr(),
                buffer.len(),
                &mut found,
            )
        };
        if status == libc::ERANGE && buffer.len() < 1 << 20 {
            buffer.resize(buffer.len() * 2, 0);
            continue;
        }
        if status != 0 || found.is_null() || entry.pw_dir.is_null() {
            return None;
        }
        // SAFETY: on success pw_dir is a NUL-terminated string inside `buffer`,
        // which outlives this borrow.
        let directory = unsafe { std::ffi::CStr::from_ptr(entry.pw_dir) }.to_bytes();
        return (!directory.is_empty())
            .then(|| PathBuf::from(OsString::from_vec(directory.to_vec())));
    }
}
#[cfg(not(unix))]
fn account_home() -> Option<PathBuf> {
    None
}

fn compile_excludes(
    raw: Option<&std::ffi::OsStr>,
    home: Option<&Path>,
) -> Result<Vec<Pattern>, String> {
    match raw {
        Some(raw) => std::env::split_paths(raw)
            .map(|path| {
                let pattern = path
                    .to_str()
                    .ok_or("Zoxide _ZO_EXCLUDE_DIRS contains invalid Unicode")?;
                Pattern::new(pattern).map_err(|error| format!("Zoxide _ZO_EXCLUDE_DIRS: {error}"))
            })
            .collect(),
        None => {
            // Upstream escapes a lossy home: a non-UTF-8 home still excludes
            // its replacement-character spelling rather than nothing.
            let pattern =
                home.and_then(|home| Pattern::new(&Pattern::escape(&home.to_string_lossy())).ok());
            Ok(pattern.into_iter().collect())
        }
    }
}

/// A dangling symlink is absent, as it is to zoxide's own read of the file.
fn present(path: &Path) -> Result<bool, String> {
    match fs::metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("Zoxide database presence check failed: {error}")),
    }
}

fn read(path: &Path, permit: &WorkerPermit) -> Result<Vec<u8>, String> {
    let result = (|| -> io::Result<Vec<u8>> {
        // A FIFO/device must never block before its descriptor can be rejected.
        #[cfg(unix)]
        let mut file = {
            use std::os::unix::fs::OpenOptionsExt;
            fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(path)?
        };
        #[cfg(not(unix))]
        let mut file = fs::File::open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(io::Error::other("database is not a regular file"));
        }
        if metadata.len() > DATABASE_BYTES as u64 {
            return Err(io::Error::other("database exceeds byte limit"));
        }
        let bytes =
            crate::loading::read_raw_checked_bounded(&mut file, permit, Some(DATABASE_BYTES))?;
        if bytes.len() as u64 != metadata.len() {
            return Err(io::Error::other(
                "database descriptor length changed while reading",
            ));
        }
        // Atomic replacement of the pathname leaves this opened inode valid.
        Ok(bytes)
    })();
    result.map_err(|error| format!("Zoxide database read failed: {error}"))
}

#[derive(Clone, Copy)]
enum Format {
    Binary,
    Text,
}
impl Format {
    fn name(self) -> &'static str {
        match self {
            Self::Binary => "binary-v3",
            Self::Text => "text-c479cc8",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reason {
    UnsupportedFormat,
    DecodeIncompatible,
    AmbiguousDatabases,
    RecordLimit,
    RelativeTextDirectory,
}
impl Reason {
    fn name(self) -> &'static str {
        match self {
            Self::UnsupportedFormat => "UnsupportedFormat",
            Self::DecodeIncompatible => "DecodeIncompatible",
            Self::AmbiguousDatabases => "AmbiguousDatabases",
            Self::RecordLimit => "RecordLimit",
            Self::RelativeTextDirectory => "RelativeTextDirectory",
        }
    }
}
#[derive(Debug)]
enum Error {
    Retry(Reason),
    Failure(String),
}
impl From<String> for Error {
    fn from(message: String) -> Self {
        Self::Failure(message)
    }
}
/// Content the native reader does not accept. Zoxide may still read it, or
/// reports its own error, so these retry through the process fallback.
fn incompatible() -> Error {
    Error::Retry(Reason::DecodeIncompatible)
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct Range32 {
    offset: u32,
    len: u32,
}
#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct Record {
    path: Range32,
    rank: f64,
    epoch: u64,
}
const _: () = {
    assert!(std::mem::size_of::<Range32>() == 8);
    assert!(std::mem::align_of::<Range32>() == 4);
    assert!(std::mem::size_of::<Record>() == 24);
    assert!(std::mem::align_of::<Record>() == 8);
};
/// Records index destinations in one UTF-8 arena that decoding validated once:
/// the text file itself, or the binary file's path bytes copied out of it.
struct Decoded {
    text: String,
    records: Vec<Record>,
}
impl Decoded {
    fn path(&self, record: Record) -> &str {
        let start = record.path.offset as usize;
        &self.text[start..start + record.path.len as usize]
    }
    fn rank(&self, now: u64, permit: &WorkerPermit) -> Result<Vec<u32>, String> {
        let mut scores = Vec::with_capacity(self.records.len());
        let mut ranked = Vec::with_capacity(self.records.len());
        for (index, record) in self.records.iter().enumerate() {
            permit.check()?;
            let age = now.saturating_sub(record.epoch);
            let factor = if age < 3600 {
                4.0
            } else if age < 86_400 {
                2.0
            } else if age < 604_800 {
                0.5
            } else {
                0.25
            };
            scores.push(record.rank * factor);
            ranked.push(index as u32);
        }
        permit.check()?;
        // Equal scores keep reverse stored order: a fixed rule of ours. Upstream
        // sorts unstably, so its order for ties is not reproducible.
        ranked.sort_unstable_by(|left, right| {
            scores[*right as usize]
                .total_cmp(&scores[*left as usize])
                .then_with(|| right.cmp(left))
        });
        permit.check()?;
        event_trace::attribute(
            "ov.zoxide.ranking_capacity_bytes",
            AttributeValue::U64(
                (scores.capacity() * std::mem::size_of::<f64>()
                    + ranked.capacity() * std::mem::size_of::<u32>()) as u64,
            ),
        );
        Ok(ranked)
    }
    fn exclude(
        &self,
        ranked: &mut Vec<u32>,
        patterns: &[Pattern],
        permit: &WorkerPermit,
    ) -> Result<(), String> {
        let mut retained = 0;
        for index in 0..ranked.len() {
            permit.check()?;
            let id = ranked[index];
            let path = self.path(self.records[id as usize]);
            if patterns.iter().any(|pattern| pattern.matches(path)) {
                continue;
            }
            ranked[retained] = id;
            retained += 1;
        }
        event_trace::attribute(
            "ov.zoxide.excluded_records",
            AttributeValue::U64((ranked.len() - retained) as u64),
        );
        ranked.truncate(retained);
        Ok(())
    }
    fn eligible(
        &self,
        ranked: &[u32],
        resolve_symlinks: bool,
        permit: &WorkerPermit,
    ) -> Result<Vec<PathBuf>, String> {
        let mut seen = HashSet::with_capacity(self.records.len());
        let mut paths = Vec::with_capacity(ranked.len().min(CHOICE_LOOKAHEAD));
        let metadata = if resolve_symlinks {
            fs::symlink_metadata
        } else {
            fs::metadata
        };
        let mut probes = 0;
        for id in ranked {
            permit.check()?;
            let bytes = self.path(self.records[*id as usize]).as_bytes();
            if !seen.insert(bytes) {
                continue;
            }
            // Native UTF-8 was validated during decoding. Unix paths can now
            // borrow its arena directly without another character scan.
            #[cfg(unix)]
            let path = {
                use std::os::unix::ffi::OsStrExt;
                Path::new(std::ffi::OsStr::from_bytes(bytes))
            };
            #[cfg(not(unix))]
            let path = Path::new(std::str::from_utf8(bytes).expect("validated database path"));
            probes += 1;
            if !metadata(path).is_ok_and(|metadata| metadata.is_dir()) {
                continue;
            }
            paths.push(path.to_owned());
            if paths.len() == CHOICE_LOOKAHEAD {
                break;
            }
        }
        event_trace::attribute("ov.zoxide.existence_probes", AttributeValue::U64(probes));
        event_trace::attribute(
            "ov.zoxide.choices",
            AttributeValue::U64(paths.len().min(CHOICE_LIMIT) as u64),
        );
        event_trace::attribute(
            "ov.zoxide.choice_limit_exceeded",
            AttributeValue::U64(u64::from(paths.len() > CHOICE_LIMIT)),
        );
        Ok(paths)
    }
}

fn push_record(
    records: &mut Vec<Record>,
    offset: usize,
    path: &str,
    rank: f64,
    epoch: u64,
) -> Result<(), Error> {
    if path.contains('\0') || !Path::new(path).is_absolute() {
        return Err(incompatible());
    }
    if records.len() == RECORD_LIMIT {
        return Err(Error::Retry(Reason::RecordLimit));
    }
    let offset = u32::try_from(offset).map_err(|_| incompatible())?;
    let len = u32::try_from(path.len()).map_err(|_| incompatible())?;
    records.push(Record {
        path: Range32 { offset, len },
        rank,
        epoch,
    });
    Ok(())
}

fn decode(bytes: Vec<u8>, format: Format, permit: &WorkerPermit) -> Result<Decoded, Error> {
    if bytes.len() > DATABASE_BYTES {
        return Err(Error::Failure(
            "Zoxide database exceeds byte limit".to_owned(),
        ));
    }
    let mut records = Vec::new();
    let text = match format {
        Format::Binary => {
            let mut text = String::with_capacity(bytes.len());
            let mut cursor = Cursor {
                bytes: &bytes,
                offset: 0,
            };
            let version = u32::from_le_bytes(cursor.take::<4>()?);
            if version != 3 {
                return Err(Error::Retry(Reason::UnsupportedFormat));
            }
            let count = cursor.u64()?;
            if count > RECORD_LIMIT as u64 {
                return Err(Error::Retry(Reason::RecordLimit));
            }
            // Every record needs length, rank and epoch before any path bytes.
            if count > (bytes.len().saturating_sub(cursor.offset) / 24) as u64 {
                return Err(incompatible());
            }
            records.reserve_exact(count as usize);
            for _ in 0..count {
                permit.check()?;
                let len = usize::try_from(cursor.u64()?).map_err(|_| incompatible())?;
                let start = cursor.offset;
                let end = start
                    .checked_add(len)
                    .filter(|end| *end <= bytes.len())
                    .ok_or_else(incompatible)?;
                cursor.offset = end;
                let rank = f64::from_le_bytes(cursor.take::<8>()?);
                // Zoxide reads any f64; the native ranking takes finite,
                // non-negative scores and leaves the rest to zoxide.
                if !rank.is_finite() || rank < 0.0 {
                    return Err(incompatible());
                }
                let epoch = cursor.u64()?;
                let path = std::str::from_utf8(&bytes[start..end]).map_err(|_| incompatible())?;
                push_record(&mut records, text.len(), path, rank, epoch)?;
                text.push_str(path);
            }
            if cursor.offset != bytes.len() {
                return Err(incompatible());
            }
            text
        }
        Format::Text => {
            // Syntax follows zoxide c479cc829442f9487170c19ef8b8a73c9a781b0c.
            let text = String::from_utf8(bytes).map_err(|_| incompatible())?;
            let mut offset = 0;
            for raw_line in text.split('\n') {
                permit.check()?;
                let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
                if !line.trim().is_empty() {
                    let (epoch, rest) = line
                        .trim_start()
                        .split_once(char::is_whitespace)
                        .ok_or_else(incompatible)?;
                    let (rank, path) = rest
                        .trim_start()
                        .split_once(char::is_whitespace)
                        .ok_or_else(incompatible)?;
                    let path = path.trim_start();
                    let epoch = epoch.parse::<u64>().map_err(|_| incompatible())?;
                    let rank = rank
                        .parse::<f64>()
                        .map_err(|_| incompatible())?
                        .clamp(0.01, 9_999_999.99);
                    if rank.is_nan() || path.is_empty() {
                        return Err(incompatible());
                    }
                    push_record(
                        &mut records,
                        offset + line.len() - path.len(),
                        path,
                        rank,
                        epoch,
                    )?;
                }
                offset += raw_line.len() + 1;
            }
            text
        }
    };
    Ok(Decoded { text, records })
}
struct Cursor<'a> {
    bytes: &'a [u8],
    offset: usize,
}
impl Cursor<'_> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N], Error> {
        let end = self.offset.checked_add(N).ok_or_else(incompatible)?;
        let slice = self.bytes.get(self.offset..end).ok_or_else(incompatible)?;
        self.offset = end;
        Ok(slice.try_into().expect("checked field width"))
    }
    fn u64(&mut self) -> Result<u64, Error> {
        Ok(u64::from_le_bytes(self.take::<8>()?))
    }
}

pub(super) fn ordered_output(output: &[u8], permit: &WorkerPermit) -> Result<Vec<PathBuf>, String> {
    if output.len() > OUTPUT_BYTES {
        return Err("query exceeds output byte limit".to_owned());
    }
    let mut seen = HashSet::new();
    let mut paths = Vec::new();
    for bytes in output
        .split(|byte| *byte == b'\n')
        .filter(|bytes| !bytes.is_empty())
    {
        permit.check()?;
        if bytes.contains(&0) {
            return Err("query returned NUL in a destination".to_owned());
        }
        #[cfg(unix)]
        let path = {
            use std::os::unix::ffi::OsStrExt;
            Path::new(std::ffi::OsStr::from_bytes(bytes))
        };
        #[cfg(not(unix))]
        let path = Path::new(
            std::str::from_utf8(bytes).map_err(|_| "query returned a non-UTF-8 destination")?,
        );
        if !path.is_absolute() {
            return Err("query returned a relative destination".to_owned());
        }
        if !seen.insert(bytes) {
            continue;
        }
        paths.push(path.to_owned());
        if paths.len() == CHOICE_LOOKAHEAD {
            break;
        }
    }
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binary(records: &[(&str, f64, u64)]) -> Vec<u8> {
        let mut bytes = 3u32.to_le_bytes().to_vec();
        bytes.extend_from_slice(&(records.len() as u64).to_le_bytes());
        for (path, rank, epoch) in records {
            bytes.extend_from_slice(&(path.len() as u64).to_le_bytes());
            bytes.extend_from_slice(path.as_bytes());
            bytes.extend_from_slice(&rank.to_le_bytes());
            bytes.extend_from_slice(&epoch.to_le_bytes());
        }
        bytes
    }

    fn names(decoded: &Decoded, now: u64) -> Vec<Vec<u8>> {
        decoded
            .rank(now, &WorkerPermit::for_test())
            .unwrap()
            .iter()
            .map(|index| {
                decoded
                    .path(decoded.records[*index as usize])
                    .as_bytes()
                    .to_vec()
            })
            .collect()
    }

    #[test]
    fn pinned_formats_share_frecency_and_reverse_stored_ties() {
        let permit = WorkerPermit::for_test();
        let now = 1_000_000;
        let facts = [
            ("/hour", 1.0, now - 3599),
            ("/day", 2.0, now - 3600),
            ("/week", 8.0, now - 86_400),
            ("/old", 16.0, now - 604_800),
            ("/future", 2.0, now + 1),
        ];
        let text: String = facts
            .iter()
            .map(|(path, rank, epoch)| format!("{epoch:010}\t{rank:010.2}\t{path}\n"))
            .collect();
        let binary_decoded = decode(binary(&facts), Format::Binary, &permit).unwrap();
        let text = decode(text.into_bytes(), Format::Text, &permit).unwrap();
        let expected = ["/future", "/old", "/week", "/day", "/hour"].map(|s| s.as_bytes().to_vec());
        assert_eq!(names(&binary_decoded, now), expected);
        assert_eq!(names(&binary_decoded, now), names(&text, now));
        let equal: Vec<_> = (0..512).map(|index| format!("/tie-{index}")).collect();
        let facts: Vec<_> = equal.iter().map(|path| (path.as_str(), 1.0, now)).collect();
        let decoded = decode(binary(&facts), Format::Binary, &permit).unwrap();
        let text: String = facts
            .iter()
            .map(|(path, rank, epoch)| format!("{epoch:010}\t{rank:010.2}\t{path}\n"))
            .collect();
        let textual = decode(text.into_bytes(), Format::Text, &permit).unwrap();
        assert_eq!(names(&decoded, now), names(&textual, now));
        assert_eq!(
            names(&decoded, now),
            equal
                .iter()
                .rev()
                .map(|s| s.as_bytes().to_vec())
                .collect::<Vec<_>>()
        );
        // Both pinned upstreams use total_cmp: positive zero ranks ahead of
        // negative zero. Equal signed zeros still reverse the stored order.
        let zeros = decode(
            binary(&[
                ("/negative-first", -0.0, now),
                ("/positive", 0.0, now),
                ("/negative-last", -0.0, now),
            ]),
            Format::Binary,
            &permit,
        )
        .unwrap();
        assert_eq!(
            names(&zeros, now),
            [
                b"/positive".to_vec(),
                b"/negative-last".to_vec(),
                b"/negative-first".to_vec()
            ]
        );
    }

    #[test]
    fn text_rank_quantization_ties_use_reverse_stored_order() {
        let permit = WorkerPermit::for_test();
        // These ranks differ before the text writer's two-decimal rounding.
        // A persisted text snapshot ranks the parsed values, not lost digits.
        let stored = [0.101_f64, 0.102, 0.103];
        let text: String = stored
            .iter()
            .enumerate()
            .map(|(index, rank)| format!("0000000000\t{rank:010.2}\t/tie-{index}\n"))
            .collect();
        let decoded = decode(text.into_bytes(), Format::Text, &permit).unwrap();
        assert_eq!(
            names(&decoded, 0),
            [b"/tie-2".to_vec(), b"/tie-1".to_vec(), b"/tie-0".to_vec()]
        );
    }

    #[test]
    fn text_parser_preserves_path_whitespace_and_normalizes_rank() {
        let permit = WorkerPermit::for_test();
        let decoded = decode(
            " \t\r\n\u{2003}10\t-inf\t /a b\tc  \r\n11 inf /last"
                .as_bytes()
                .to_vec(),
            Format::Text,
            &permit,
        )
        .unwrap();
        assert_eq!(decoded.path(decoded.records[0]), "/a b\tc  ");
        assert_eq!(decoded.records[0].rank, 0.01);
        assert_eq!(decoded.records[1].rank, 9_999_999.99);
        assert_eq!(decoded.path(decoded.records[1]), "/last");
        for text in ["bad", "1 NaN /x", "1 2", "1 2 ", "-1 2 /x", "1 x /x"] {
            assert!(matches!(
                decode(text.as_bytes().to_vec(), Format::Text, &permit),
                Err(Error::Retry(Reason::DecodeIncompatible))
            ));
        }
    }

    #[test]
    fn content_zoxide_may_read_retries_and_only_the_byte_cap_fails() {
        let permit = WorkerPermit::for_test();
        let retried = |bytes: Vec<u8>| {
            matches!(
                decode(bytes, Format::Binary, &permit),
                Err(Error::Retry(Reason::DecodeIncompatible))
            )
        };
        let valid = binary(&[("/path", 1.0, 0)]);
        for end in 0..valid.len() {
            assert!(retried(valid[..end].to_vec()), "{end}");
        }
        let mut trailing = valid.clone();
        trailing.push(0);
        assert!(retried(trailing));
        for rank in [-1.0, f64::NAN, f64::INFINITY] {
            assert!(retried(binary(&[("/path", rank, 0)])));
        }
        for path in ["relative", "", "/bad\0path"] {
            assert!(retried(binary(&[(path, 1.0, 0)])));
        }
        let mut non_utf8 = binary(&[("/pa", 1.0, 0)]);
        non_utf8[21] = 0xff;
        assert!(retried(non_utf8));
        assert!(matches!(
            decode(4u32.to_le_bytes().to_vec(), Format::Binary, &permit),
            Err(Error::Retry(Reason::UnsupportedFormat))
        ));
        let mut excessive = 3u32.to_le_bytes().to_vec();
        excessive.extend_from_slice(&((RECORD_LIMIT + 1) as u64).to_le_bytes());
        assert!(matches!(
            decode(excessive, Format::Binary, &permit),
            Err(Error::Retry(Reason::RecordLimit))
        ));
        let lines: String = (0..=RECORD_LIMIT)
            .map(|index| format!("0 1 /{index}\n"))
            .collect();
        assert!(matches!(
            decode(lines.into_bytes(), Format::Text, &permit),
            Err(Error::Retry(Reason::RecordLimit))
        ));
        assert!(matches!(
            decode(vec![0; DATABASE_BYTES + 1], Format::Binary, &permit),
            Err(Error::Failure(_))
        ));
    }

    #[test]
    fn existence_and_dedup_preserve_raw_dot_spelling() {
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().join("directory");
        fs::create_dir(&path).unwrap();
        let raw = format!("{}/./directory", fixture.path().display());
        let plain = path.to_str().unwrap();
        let decoded = decode(
            binary(&[
                (plain, 1.0, 0),
                (&raw, 1.0, 0),
                (plain, 2.0, 0),
                ("/certainly-missing-c723", 100.0, 0),
            ]),
            Format::Binary,
            &WorkerPermit::for_test(),
        )
        .unwrap();
        let permit = WorkerPermit::for_test();
        let paths = decoded
            .eligible(&decoded.rank(0, &permit).unwrap(), false, &permit)
            .unwrap();
        assert_eq!(
            paths.iter().map(|p| p.as_os_str()).collect::<Vec<_>>(),
            [path.as_os_str(), std::ffi::OsStr::new(&raw)]
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlink_policy_matches_upstream_and_dangling_links_are_absent() {
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().join("real");
        let link = fixture.path().join("link");
        let dangling = fixture.path().join("dangling");
        fs::create_dir(&path).unwrap();
        std::os::unix::fs::symlink(&path, &link).unwrap();
        std::os::unix::fs::symlink(fixture.path().join("missing"), &dangling).unwrap();
        let permit = WorkerPermit::for_test();
        let decoded = decode(
            binary(&[
                (path.to_str().unwrap(), 1.0, 0),
                (link.to_str().unwrap(), 1.0, 0),
                (dangling.to_str().unwrap(), 1.0, 0),
            ]),
            Format::Binary,
            &permit,
        )
        .unwrap();
        let ranks = decoded.rank(0, &permit).unwrap();
        assert_eq!(
            decoded.eligible(&ranks, false, &permit).unwrap(),
            [link, path.clone()]
        );
        assert_eq!(decoded.eligible(&ranks, true, &permit).unwrap(), [path]);
    }

    #[cfg(unix)]
    fn fixture_settings(dir: &Path) -> (Settings, PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let executable = dir.join("zoxide-stub");
        let calls = dir.join("calls");
        // All controlled shell arguments are quoted; this fixture never uses env mutation.
        fs::write(&executable, "#!/bin/sh\nprintf 'call\\n' >> \"$_ZO_DATA_DIR/calls\"\nprintf '/from-process\\n/from-process\\n/from-process/./raw\\n'\n").unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        let mut settings = Settings::empty();
        settings.policy_mut().data_dir = Some(dir.to_owned());
        settings.startup_root = Some(dir.to_owned());
        settings.executable = executable.into_os_string();
        (settings, calls)
    }

    #[cfg(unix)]
    #[test]
    fn native_supported_files_never_spawn_and_temp_files_are_ignored() {
        let fixture = tempfile::tempdir().unwrap();
        let (settings, calls) = fixture_settings(fixture.path());
        let permit = WorkerPermit::for_test();
        fs::write(fixture.path().join("tmp_crashed"), []).unwrap();
        assert_eq!(
            settings.load(&permit).unwrap_err(),
            "No zoxide history found"
        );
        fs::write(
            fixture.path().join("db.zo"),
            binary(&[(fixture.path().to_str().unwrap(), 1.0, 0)]),
        )
        .unwrap();
        assert_eq!(settings.load(&permit).unwrap(), [fixture.path()]);
        fs::remove_file(fixture.path().join("db.zo")).unwrap();
        fs::write(
            fixture.path().join("db.txt"),
            format!("0 1 {}", fixture.path().display()),
        )
        .unwrap();
        assert_eq!(settings.load(&permit).unwrap(), [fixture.path()]);
        assert!(!calls.exists());
    }

    #[cfg(unix)]
    #[test]
    fn ambiguity_unknown_version_and_incompatible_text_each_fallback_once() {
        let fixture = tempfile::tempdir().unwrap();
        let (settings, calls) = fixture_settings(fixture.path());
        let permit = WorkerPermit::for_test();
        let bin = fixture.path().join("db.zo");
        let txt = fixture.path().join("db.txt");
        let expected = [
            PathBuf::from("/from-process"),
            PathBuf::from("/from-process/./raw"),
        ];
        fs::write(&bin, 4u32.to_le_bytes()).unwrap();
        assert_eq!(settings.load(&permit).unwrap(), expected);
        fs::remove_file(&bin).unwrap();
        fs::write(&txt, "0 1 /native\nnew incompatible schema").unwrap();
        assert_eq!(settings.load(&permit).unwrap(), expected);
        fs::write(&bin, binary(&[("/binary", 1.0, 0)])).unwrap();
        fs::write(&txt, "0 1 /text").unwrap();
        assert_eq!(settings.load(&permit).unwrap(), expected);
        assert_eq!(fs::read_to_string(&calls).unwrap(), "call\ncall\ncall\n");
        fs::remove_file(&txt).unwrap();
        // Content the native reader rejects is zoxide's to read or reject.
        fs::write(&bin, [3, 0, 0, 0]).unwrap();
        assert_eq!(settings.load(&permit).unwrap(), expected);
        assert_eq!(
            fs::read_to_string(&calls).unwrap(),
            "call\ncall\ncall\ncall\n"
        );
    }

    #[test]
    fn process_output_keeps_order_and_raw_spelling_and_rejects_unsafe_paths() {
        let permit = WorkerPermit::for_test();
        assert_eq!(
            ordered_output(b"/a\n/a/./b\n/a/b\n/a\n", &permit)
                .unwrap()
                .iter()
                .map(|p| p.as_os_str())
                .collect::<Vec<_>>(),
            [
                std::ffi::OsStr::new("/a"),
                std::ffi::OsStr::new("/a/./b"),
                std::ffi::OsStr::new("/a/b")
            ]
        );
        assert!(ordered_output(b"/a\nrelative\n", &permit).is_err());
        assert!(ordered_output(b"/a\0b", &permit).is_err());
        assert!(ordered_output(&vec![b'/'; OUTPUT_BYTES + 1], &permit).is_err());
        let excessive: String = (0..=CHOICE_LIMIT)
            .map(|index| format!("/choice-{index}\n"))
            .collect();
        assert_eq!(
            ordered_output(excessive.as_bytes(), &permit).unwrap().len(),
            CHOICE_LOOKAHEAD
        );
    }

    #[test]
    fn fallback_ignores_unpublished_paths_after_the_overflow_witness() {
        let mut output: Vec<u8> = (0..CHOICE_LOOKAHEAD)
            .flat_map(|index| format!("/choice-{index}\n").into_bytes())
            .collect();
        output.extend_from_slice(b"relative\n/bad\0name\n\xff\n");
        let paths = ordered_output(&output, &WorkerPermit::for_test()).unwrap();
        assert_eq!(paths.len(), CHOICE_LOOKAHEAD);
        assert_eq!(
            paths.last().unwrap(),
            &PathBuf::from(format!("/choice-{}", CHOICE_LIMIT))
        );
    }

    #[cfg(unix)]
    #[test]
    fn absolute_source_and_fallback_do_not_require_a_startup_directory() {
        let fixture = tempfile::tempdir().unwrap();
        let (mut settings, calls) = fixture_settings(fixture.path());
        let permit = WorkerPermit::for_test();
        for startup in [None, Some(fixture.path().join("removed-startup"))] {
            settings.startup_root = startup;
            fs::write(
                fixture.path().join("db.zo"),
                binary(&[(fixture.path().to_str().unwrap(), 1.0, 0)]),
            )
            .unwrap();
            assert_eq!(settings.load(&permit).unwrap(), [fixture.path()]);
            fs::write(fixture.path().join("db.zo"), 4u32.to_le_bytes()).unwrap();
            assert_eq!(settings.load(&permit).unwrap().len(), 2);
        }
        assert_eq!(fs::read_to_string(calls).unwrap(), "call\ncall\n");
        settings.policy_mut().data_dir = Some("relative".into());
        settings.startup_root = None;
        assert!(settings
            .load(&permit)
            .unwrap_err()
            .contains("relative _ZO_DATA_DIR"));
    }

    fn environment(pairs: &[(&str, &str)]) -> [Option<OsString>; ENVIRONMENT.len()] {
        ENVIRONMENT.map(|key| {
            pairs
                .iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| OsString::from(value))
        })
    }

    #[test]
    fn startup_source_policy_is_explicit_and_uses_platform_data_defaults() {
        let captured = environment(&[
            ("HOME", "/home/fixture"),
            ("USERPROFILE", "C:\\Users\\fixture"),
            ("XDG_DATA_HOME", "/data/local"),
            ("LOCALAPPDATA", "C:\\Data"),
            ("_ZO_RESOLVE_SYMLINKS", "1"),
            ("PATH", "/captured/path"),
        ]);
        let unused = || panic!("HOME is set; the account home is not consulted");
        assert_eq!(
            home(&captured, unused),
            Some(PathBuf::from("/home/fixture"))
        );
        let policy = Policy::derive(&captured, unused);
        #[cfg(all(unix, not(target_os = "macos")))]
        assert_eq!(policy.data_dir, Some(PathBuf::from("/data/local/zoxide")));
        #[cfg(target_os = "macos")]
        assert_eq!(
            policy.data_dir,
            Some(PathBuf::from(
                "/home/fixture/Library/Application Support/zoxide"
            ))
        );
        let mut settings = Settings::empty();
        settings.environment = captured;
        assert!(settings.resolve_symlinks());
        let captured = environment(&[
            ("HOME", "/home/fixture"),
            ("XDG_DATA_HOME", "relative-ignored"),
            ("_ZO_DATA_DIR", "relative-explicit"),
        ]);
        assert_eq!(
            Policy::derive(&captured, unused).data_dir,
            Some(PathBuf::from("relative-explicit"))
        );
        settings.environment = captured.clone();
        assert!(!settings.resolve_symlinks());
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            let mut captured = captured;
            captured[0] = None;
            assert_eq!(
                Policy::derive(&captured, unused).data_dir,
                Some(PathBuf::from("/home/fixture/.local/share/zoxide"))
            );
        }
    }

    #[test]
    fn startup_capture_defers_policy_to_the_loading_worker() {
        let settings = Settings::capture();
        assert!(settings.policy.get().is_none());
        assert_eq!(
            settings.environment[9],
            std::env::var_os("PATH"),
            "raw values are captured as they were at startup"
        );
    }

    #[cfg(unix)]
    #[test]
    fn account_home_reads_the_password_database() {
        let home = account_home().expect("the test account has a home directory");
        assert!(home.is_absolute(), "{}", home.display());
    }

    #[test]
    fn account_home_fallback_applies_when_home_is_unset_or_empty() {
        for captured in [environment(&[]), environment(&[("HOME", "")])] {
            let account = || Some(PathBuf::from("/account/home"));
            assert_eq!(
                home(&captured, account),
                Some(PathBuf::from("/account/home"))
            );
            let policy = Policy::derive(&captured, account);
            assert!(policy.exclude.unwrap()[0].matches("/account/home"));
            #[cfg(all(unix, not(target_os = "macos")))]
            assert_eq!(
                policy.data_dir,
                Some(PathBuf::from("/account/home/.local/share/zoxide"))
            );
        }
    }

    #[test]
    fn exclude_globs_preserve_pinned_literal_wildcard_and_class_semantics() {
        let raw = std::env::join_paths(["/literal", "/wild/*", "/class/[ab]"]).unwrap();
        let patterns = compile_excludes(Some(&raw), None).unwrap();
        let matches = |path: &str| patterns.iter().any(|pattern| pattern.matches(path));
        assert!(matches("/literal"));
        assert!(!matches("/literal/child"));
        assert!(matches("/wild/child"));
        // Pattern::matches uses its default options, so '*' also matches
        // separators. Filesystem glob traversal has different defaults.
        assert!(matches("/wild/child/grandchild"));
        assert!(matches("/class/a"));
        assert!(matches("/class/b"));
        assert!(!matches("/class/c"));
        let explicit_empty =
            compile_excludes(Some(std::ffi::OsStr::new("")), Some(Path::new("/home"))).unwrap();
        assert!(!explicit_empty
            .iter()
            .any(|pattern| pattern.matches("/home")));
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_home_excludes_its_lossy_spelling() {
        use std::os::unix::ffi::OsStrExt;
        let home = Path::new(std::ffi::OsStr::from_bytes(b"/home/a\xffb"));
        let patterns = compile_excludes(None, Some(home)).unwrap();
        assert_eq!(patterns.len(), 1);
        assert!(patterns[0].matches("/home/a\u{fffd}b"));
        assert!(!patterns[0].matches("/home/ab"));
    }

    #[test]
    fn default_home_exclude_is_a_literal_glob_and_filtering_allocates_nothing() {
        let home = Path::new("/home/a[b]*?");
        let patterns = compile_excludes(None, Some(home)).unwrap();
        assert!(patterns[0].matches("/home/a[b]*?"));
        assert!(!patterns[0].matches("/home/ab-other"));
        assert!(!patterns[0].matches("/home/a[b]*?/child"));
        let permit = WorkerPermit::for_test();
        let decoded = decode(
            binary(&[
                ("/home/a[b]*?", 3.0, 0),
                ("/home/a[b]*?/child", 2.0, 0),
                ("/home/ab-other", 1.0, 0),
            ]),
            Format::Binary,
            &permit,
        )
        .unwrap();
        let mut ranked = decoded.rank(0, &permit).unwrap();
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            decoded.exclude(&mut ranked, &patterns, &permit).unwrap()
        });
        assert_eq!(allocations, 0);
        assert_eq!(ranked, [1, 2]);
    }

    #[cfg(unix)]
    #[test]
    fn native_formats_apply_home_and_explicit_glob_exclusions() {
        let fixture = tempfile::tempdir().unwrap();
        let (mut settings, calls) = fixture_settings(fixture.path());
        let home = fixture.path().join("home[a]*?");
        let child = home.join("child");
        let outside = fixture.path().join("outside");
        fs::create_dir_all(&child).unwrap();
        fs::create_dir(&outside).unwrap();
        settings.policy_mut().exclude = compile_excludes(None, Some(&home));
        let records = [
            (home.to_str().unwrap(), 1.0, 0),
            (child.to_str().unwrap(), 1.0, 0),
            (outside.to_str().unwrap(), 1.0, 0),
        ];
        let text: String = records
            .iter()
            .map(|(path, rank, epoch)| format!("{epoch}\t{rank}\t{path}\n"))
            .collect();
        let text_file = fixture.path().join("db.txt");
        let binary_file = fixture.path().join("db.zo");
        fs::write(&text_file, &text).unwrap();
        let permit = WorkerPermit::for_test();
        assert_eq!(
            settings.load(&permit).unwrap(),
            [outside.clone(), child.clone()]
        );
        let raw = std::env::join_paths([
            Pattern::escape(child.to_str().unwrap()),
            Pattern::escape(outside.to_str().unwrap()),
        ])
        .unwrap();
        settings.policy_mut().exclude = compile_excludes(Some(&raw), Some(&home));
        // An explicit list replaces the default home exclusion.
        assert_eq!(
            settings.load(&permit).unwrap().as_slice(),
            std::slice::from_ref(&home)
        );
        fs::remove_file(&text_file).unwrap();
        fs::write(&binary_file, binary(&records)).unwrap();
        assert_eq!(
            settings.load(&permit).unwrap().as_slice(),
            std::slice::from_ref(&home)
        );
        settings.policy_mut().exclude = compile_excludes(None, Some(&home));
        assert_eq!(settings.load(&permit).unwrap(), [outside, child]);
        assert!(!calls.exists());
    }

    #[cfg(unix)]
    #[test]
    fn invalid_exclusion_settings_fail_both_native_formats() {
        let fixture = tempfile::tempdir().unwrap();
        let (mut settings, calls) = fixture_settings(fixture.path());
        let captured = Policy::derive(&environment(&[("_ZO_EXCLUDE_DIRS", "[invalid")]), || None);
        assert!(captured.exclude.is_err());
        settings.policy_mut().exclude = captured.exclude;
        let text_file = fixture.path().join("db.txt");
        fs::write(&text_file, format!("0 1 {}", fixture.path().display())).unwrap();
        let permit = WorkerPermit::for_test();
        assert!(settings
            .load(&permit)
            .unwrap_err()
            .contains("_ZO_EXCLUDE_DIRS"));
        fs::remove_file(&text_file).unwrap();
        fs::write(
            fixture.path().join("db.zo"),
            binary(&[(fixture.path().to_str().unwrap(), 1.0, 0)]),
        )
        .unwrap();
        assert!(settings
            .load(&permit)
            .unwrap_err()
            .contains("_ZO_EXCLUDE_DIRS"));
        assert!(!calls.exists());
        // Unsupported-format authority still belongs to the installed process,
        // even when native exclusion compilation rejected the captured setting.
        fs::write(fixture.path().join("db.zo"), 4u32.to_le_bytes()).unwrap();
        assert_eq!(settings.load(&permit).unwrap().len(), 2);
        assert_eq!(fs::read_to_string(calls).unwrap(), "call\n");
    }

    #[cfg(unix)]
    #[test]
    fn relative_text_directory_falls_back_in_startup_while_binary_reads_natively() {
        let fixture = tempfile::tempdir().unwrap();
        let (mut settings, _) = fixture_settings(fixture.path());
        settings.policy_mut().data_dir = Some("data".into());
        settings.startup_root = Some(fixture.path().to_owned());
        let data = fixture.path().join("data");
        fs::create_dir(&data).unwrap();
        fs::write(
            data.join("db.txt"),
            format!("0 1 {}", fixture.path().display()),
        )
        .unwrap();
        let permit = WorkerPermit::for_test();
        // The stub logs to "$_ZO_DATA_DIR/calls", relative to its working directory.
        assert_eq!(settings.load(&permit).unwrap().len(), 2);
        assert_eq!(fs::read_to_string(data.join("calls")).unwrap(), "call\n");
        fs::remove_file(data.join("db.txt")).unwrap();
        fs::write(
            data.join("db.zo"),
            binary(&[(fixture.path().to_str().unwrap(), 1.0, 0)]),
        )
        .unwrap();
        assert_eq!(settings.load(&permit).unwrap(), [fixture.path()]);
        assert_eq!(fs::read_to_string(data.join("calls")).unwrap(), "call\n");
    }

    #[test]
    fn maximum_record_decode_and_sort_use_four_bulk_allocations() {
        let permit = WorkerPermit::for_test();
        let records: Vec<_> = (0..RECORD_LIMIT)
            .map(|index| ("/fixture", (index % 257) as f64, index as u64))
            .collect();
        let bytes = binary(&records);
        let ((decoded, ranked), allocations) = crate::alloc_count::count_allocations(|| {
            let decoded = decode(bytes, Format::Binary, &permit).unwrap();
            let ranked = decoded.rank(1_000_000, &permit).unwrap();
            (decoded, ranked)
        });
        // One path arena, one record array, one score array and one rank-ID
        // array. Sorting does no allocation, including at the record bound.
        assert_eq!(allocations, 4);
        assert_eq!(ranked.len(), RECORD_LIMIT);
        for pair in ranked.windows(2) {
            let left = decoded.records[pair[0] as usize];
            let right = decoded.records[pair[1] as usize];
            assert!(left.rank >= right.rank);
            if left.rank == right.rank {
                assert!(pair[0] > pair[1]);
            }
        }
    }

    #[test]
    fn eligibility_keeps_ranked_limit_and_one_overflow_witness() {
        let fixture = tempfile::tempdir().unwrap();
        // Distinct raw aliases resolve to one real directory, avoiding thousands
        // of filesystem fixture entries while exercising the real metadata loop.
        let paths: Vec<_> = (0..CHOICE_LOOKAHEAD + 1)
            .map(|index| {
                let mut path = format!("{}/", fixture.path().display());
                for bit in 0..13 {
                    path.push_str(if index & (1 << bit) == 0 { "./" } else { ".//" });
                }
                path
            })
            .collect();
        let records: Vec<_> = paths
            .iter()
            .enumerate()
            .map(|(index, path)| (path.as_str(), index as f64 + 1.0, 0))
            .collect();
        let permit = WorkerPermit::for_test();
        let decoded = decode(binary(&records), Format::Binary, &permit).unwrap();
        let ranked = decoded.rank(0, &permit).unwrap();
        let choices = decoded.eligible(&ranked, false, &permit).unwrap();
        assert_eq!(choices.len(), CHOICE_LOOKAHEAD);
        assert!(choices
            .iter()
            .zip(paths.iter().rev())
            .all(|(actual, expected)| actual.as_os_str() == std::ffi::OsStr::new(expected)));
        let exact = decoded
            .eligible(&ranked[..CHOICE_LIMIT], false, &permit)
            .unwrap();
        assert_eq!(exact.len(), CHOICE_LIMIT);
    }

    #[test]
    fn eligibility_allocates_only_bulk_storage_and_final_choices() {
        let fixture = tempfile::tempdir().unwrap();
        let paths: Vec<_> = (0..32)
            .map(|index| fixture.path().join(index.to_string()))
            .collect();
        for path in &paths {
            fs::create_dir(path).unwrap();
        }
        let records: Vec<_> = paths
            .iter()
            .map(|path| (path.to_str().unwrap(), 1.0, 0))
            .collect();
        let permit = WorkerPermit::for_test();
        let decoded = decode(binary(&records), Format::Binary, &permit).unwrap();
        let ranked = decoded.rank(0, &permit).unwrap();
        // Initialize trace TLS outside the measured worker preparation.
        let _ = decoded.eligible(&ranked, false, &permit).unwrap();
        let (eligible, allocations) = crate::alloc_count::count_allocations(|| {
            decoded.eligible(&ranked, false, &permit).unwrap()
        });
        assert_eq!(eligible.len(), paths.len());
        assert_eq!(allocations, paths.len() as u64 + 2);
    }

    #[cfg(unix)]
    #[test]
    fn relative_source_stays_at_startup_for_native_and_fallback() {
        let fixture = tempfile::tempdir().unwrap();
        let data = fixture.path().join("data");
        fs::create_dir(&data).unwrap();
        let (mut settings, calls) = fixture_settings(&data);
        settings.policy_mut().data_dir = Some("data".into());
        settings.startup_root = Some(fixture.path().to_owned());
        let root = fixture.path().join("browsed/subdirectory");
        fs::create_dir_all(&root).unwrap();
        fs::write(
            data.join("db.zo"),
            binary(&[(fixture.path().to_str().unwrap(), 1.0, 0)]),
        )
        .unwrap();
        assert_eq!(
            settings.load(&WorkerPermit::for_test()).unwrap(),
            [fixture.path()]
        );
        assert!(!calls.exists());
        fs::write(data.join("db.zo"), 4u32.to_le_bytes()).unwrap();
        assert_eq!(settings.load(&WorkerPermit::for_test()).unwrap().len(), 2);
        assert_eq!(fs::read_to_string(calls).unwrap(), "call\n");
    }

    #[cfg(unix)]
    #[test]
    fn resource_and_access_failures_do_not_launch_fallback() {
        let fixture = tempfile::tempdir().unwrap();
        let (settings, calls) = fixture_settings(fixture.path());
        let database = fixture.path().join("db.zo");
        let permit = WorkerPermit::for_test();
        fs::create_dir(&database).unwrap();
        assert!(settings.load(&permit).unwrap_err().contains("regular file"));
        fs::remove_dir(&database).unwrap();
        let file = fs::File::create(&database).unwrap();
        file.set_len(DATABASE_BYTES as u64 + 1).unwrap();
        assert!(settings.load(&permit).unwrap_err().contains("byte limit"));
        assert!(!calls.exists());
    }

    #[cfg(unix)]
    #[test]
    fn dangling_database_links_are_absent() {
        let fixture = tempfile::tempdir().unwrap();
        let (settings, calls) = fixture_settings(fixture.path());
        let permit = WorkerPermit::for_test();
        let missing = fixture.path().join("missing");
        std::os::unix::fs::symlink(&missing, fixture.path().join("db.zo")).unwrap();
        assert_eq!(
            settings.load(&permit).unwrap_err(),
            "No zoxide history found"
        );
        // A dangling binary link beside a real text database is not ambiguous.
        fs::write(
            fixture.path().join("db.txt"),
            format!("0 1 {}", fixture.path().display()),
        )
        .unwrap();
        assert_eq!(settings.load(&permit).unwrap(), [fixture.path()]);
        assert!(!calls.exists());
    }

    #[cfg(unix)]
    #[test]
    fn fallback_obeys_the_initiating_request_deadline() {
        let fixture = tempfile::tempdir().unwrap();
        let (settings, _) = fixture_settings(fixture.path());
        fs::write(fixture.path().join("db.zo"), 4u32.to_le_bytes()).unwrap();
        fs::write(&settings.executable, "#!/bin/sh\nwhile :; do :; done\n").unwrap();
        let job = crate::worker::WorkerJob::spawn_with_deadline(
            "Zoxide deadline fixture",
            Duration::from_millis(100),
            move |permit| settings.load(permit),
        );
        assert!(job.wait_result().unwrap_err().contains("timed out"));
    }

    /// One sample per fresh test process. Supply an absolute db.zo or db.txt
    /// in OV_ZOXIDE_PROFILE_FILE. Optional OV_ZOXIDE_PROFILE_NOW fixes the
    /// frecency clock; OV_ZOXIDE_PROFILE_OUTPUT names a new file for raw ordered
    /// paths. Source settings come from the ordinary captured zoxide inputs.
    /// Descriptor reads and settings capture are outside the measured phases.
    #[test]
    #[ignore = "diagnostic native database profile; requires an explicit external fixture"]
    fn native_database_profile() {
        use crate::directory::profile_harness::sample;
        use std::io::Write;

        let path = PathBuf::from(
            std::env::var_os("OV_ZOXIDE_PROFILE_FILE")
                .expect("OV_ZOXIDE_PROFILE_FILE must name an absolute database file"),
        );
        assert!(
            path.is_absolute(),
            "OV_ZOXIDE_PROFILE_FILE must be absolute"
        );
        let format = match path.file_name().and_then(std::ffi::OsStr::to_str) {
            Some("db.zo") => Format::Binary,
            Some("db.txt") => Format::Text,
            _ => panic!("OV_ZOXIDE_PROFILE_FILE must end in db.zo or db.txt"),
        };
        let now = std::env::var("OV_ZOXIDE_PROFILE_NOW")
            .map(|value| {
                value
                    .parse::<u64>()
                    .expect("OV_ZOXIDE_PROFILE_NOW must be an unsigned Unix epoch")
            })
            .unwrap_or_else(|_| {
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_secs()
            });
        let output = std::env::var_os("OV_ZOXIDE_PROFILE_OUTPUT").map(PathBuf::from);
        let settings = Settings::capture();
        let permit = WorkerPermit::for_test();
        let bytes = read(&path, &permit).expect("profile database must be a bounded regular file");
        let byte_count = bytes.len();
        let patterns = settings
            .policy()
            .exclude
            .as_ref()
            .expect("valid exclusion settings")
            .as_slice();
        // Set up shared per-thread counters before the single actual sample.
        let _ = sample(|| ());
        let (decoded, decode_phase) = sample(|| decode(bytes, format, &permit));
        let decoded = decoded.expect("profile database must use a supported intact format");
        let (ranked, rank_phase) = sample(|| decoded.rank(now, &permit));
        let mut ranked = ranked.expect("profile ranking must complete");
        let exclude_phase = if patterns.is_empty() {
            None
        } else {
            let (result, phase) = sample(|| decoded.exclude(&mut ranked, patterns, &permit));
            result.expect("profile exclusion must complete");
            Some(phase)
        };
        let (paths, eligible_phase) =
            sample(|| decoded.eligible(&ranked, settings.resolve_symlinks(), &permit));
        let paths = paths.expect("profile eligibility must complete within choice bounds");
        if let Some(output) = output {
            assert!(
                output.is_absolute(),
                "OV_ZOXIDE_PROFILE_OUTPUT must be absolute"
            );
            // Never overwrite an input database, including through an alias.
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(output)
                .expect("OV_ZOXIDE_PROFILE_OUTPUT must name a new writable file");
            for path in &paths {
                file.write_all(path.to_str().expect("native UTF-8 destination").as_bytes())
                    .unwrap();
                file.write_all(b"\n").unwrap();
            }
        }
        let record = serde_json::json!({
            "profile": "zoxide-native-database",
            "scope": "current-thread user-mode counters; settings and file read excluded; no subprocess or fallback",
            "file": path,
            "format": format.name(),
            "now": now,
            "bytes": byte_count,
            "records": decoded.records.len(),
            "excluded_records": decoded.records.len() - ranked.len(),
            "choices": paths.len(),
            "decoded_capacity_bytes": decoded.text.capacity() + decoded.records.capacity() * std::mem::size_of::<Record>(),
            "rank_ids_capacity_bytes": ranked.capacity() * std::mem::size_of::<u32>(),
            "decode": decode_phase,
            "rank": rank_phase,
            "exclude": exclude_phase,
            "eligible": eligible_phase,
        });
        println!("OV_ZOXIDE_PROFILE_JSON={record}");
    }
}
