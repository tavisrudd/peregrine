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
            event_trace::attribute("pere.zoxide.backend", AttributeValue::Text(format.name()));
            event_trace::attribute(
                "pere.zoxide.database_bytes",
                AttributeValue::U64(bytes.len() as u64),
            );
            match decode(bytes, format, permit) {
                Ok(decoded) => {
                    event_trace::attribute(
                        "pere.zoxide.records",
                        AttributeValue::U64(decoded.records.len() as u64),
                    );
                    event_trace::attribute(
                        "pere.zoxide.decoded_capacity_bytes",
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
            event_trace::attribute("pere.zoxide.backend", AttributeValue::Text("process"));
            event_trace::attribute(
                "pere.zoxide.fallback_reason",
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
                    "pere.zoxide.output_bytes",
                    AttributeValue::U64(output.stdout.len() as u64),
                );
                if !output.success() {
                    let message = String::from_utf8_lossy(&output.stderr);
                    return Err(if message.trim().is_empty() {
                        "query failed or exceeded its output/time limit".to_owned()
                    } else {
                        pere_text::sanitize_label_owned(message.trim().to_owned())
                    });
                }
                ordered_output(&output.stdout, permit)
            })();
            result.map_err(|error| {
                let error = pere_text::sanitize_label_owned(error);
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
            "pere.zoxide.ranking_capacity_bytes",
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
            "pere.zoxide.excluded_records",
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
        event_trace::attribute("pere.zoxide.existence_probes", AttributeValue::U64(probes));
        event_trace::attribute(
            "pere.zoxide.choices",
            AttributeValue::U64(paths.len().min(CHOICE_LIMIT) as u64),
        );
        event_trace::attribute(
            "pere.zoxide.choice_limit_exceeded",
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
mod tests;
