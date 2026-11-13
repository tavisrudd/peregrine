//! The `M-x` history: the commands accepted from `M-x`, most recent first,
//! distinct and bounded, kept across sessions in `command-history` in the
//! state directory (one qualified name per line). The file is read and
//! written on workers; the UI thread only edits the list. A write re-reads
//! the file and merges it under this session's list, so another viewer's
//! commands survive, and it writes nothing when the file exists but cannot
//! be read. A write started while another runs waits for it, so this
//! session's writes never overlap. Quitting waits briefly for a pending
//! write through the session's quit wait (`src/tui/quit_wait.rs`).

use super::quit_wait::PendingSave;
use crate::worker::WorkerJob;
use std::path::PathBuf;

/// How many commands the history keeps.
const LIMIT: usize = 100;

/// The file's name in the state directory.
const FILE: &str = "command-history";

#[derive(Default)]
pub(super) struct CommandHistory {
    /// Qualified names, most recent first.
    names: Vec<String>,
    path: Option<PathBuf>,
    read: Option<WorkerJob<Vec<String>>>,
    write: Option<WorkerJob<()>>,
    /// The list changed while a write was running.
    unsaved: bool,
    /// A read or write failed and `*log*` has said so: later failures stay
    /// quiet.
    reported: bool,
}

impl CommandHistory {
    /// The history kept in `state_dir`, read on a worker. Until the read
    /// lands, `M-x` shows this session's commands as they are.
    pub(super) fn open(state_dir: Option<PathBuf>) -> Self {
        let path = state_dir.map(|dir| dir.join(FILE));
        let read = path
            .clone()
            .map(|path| WorkerJob::spawn_waking("M-x history read", move |_| read(&path)));
        Self {
            path,
            read,
            ..Self::default()
        }
    }

    /// Qualified names, most recent first.
    pub(super) fn names(&self) -> &[String] {
        &self.names
    }

    /// `name` was accepted from `M-x`: it moves to the front, and the list
    /// is written on a worker.
    pub(super) fn record(&mut self, name: String) {
        self.names.retain(|kept| *kept != name);
        self.names.insert(0, name);
        self.names.truncate(LIMIT);
        self.unsaved = true;
        self.start_write();
    }

    /// Collect a finished read or write. Returns a failure for `*log*`, the
    /// first one only.
    pub(super) fn poll(&mut self) -> Option<String> {
        let mut failure = None;
        if let Some(result) = self.read.as_ref().and_then(WorkerJob::poll) {
            self.read = None;
            match result {
                // This session's commands are the more recent ones.
                Ok(saved) => merge(&mut self.names, saved),
                Err(error) => failure = Some(format!("M-x history not read: {error}")),
            }
            self.start_write();
        }
        if let Some(result) = self.write.as_ref().and_then(WorkerJob::poll) {
            self.write = None;
            if let Err(error) = result {
                failure = Some(format!("M-x history not saved: {error}"));
            }
            self.start_write();
        }
        let failure = failure.filter(|_| !self.reported);
        self.reported |= failure.is_some();
        failure
    }

    /// Write the newest list unless a read or write is still running; the
    /// read must land first, so its names are kept.
    fn start_write(&mut self) {
        if !self.unsaved || self.read.is_some() || self.write.is_some() {
            return;
        }
        let Some(path) = self.path.clone() else {
            return;
        };
        self.unsaved = false;
        let mut names = self.names.clone();
        self.write = Some(WorkerJob::spawn_waking("M-x history write", move |_| {
            #[cfg(test)]
            tests::note_writer_thread();
            #[cfg(test)]
            tests::wait_at_write_gate()?;
            // Another viewer may have saved since: keep its names after ours.
            // A file that exists but cannot be read is left as it is.
            merge(&mut names, read(&path)?);
            let mut text = names.join("\n");
            text.push('\n');
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
            }
            pere_text::fs::write_atomic(&path, text.as_bytes())
                .map_err(|error| format!("{}: {error}", path.display()))
        }));
    }

    /// Whether a read or write is still running.
    #[cfg(test)]
    pub(super) fn busy(&self) -> bool {
        self.read.is_some() || self.write.is_some()
    }
}

/// A quit waits briefly for the history's write; a late one is abandoned.
impl PendingSave for CommandHistory {
    /// Whether this session's list has a write running or still to start,
    /// so quitting now could lose the newest command. A read alone is not a
    /// save, and without a state directory nothing is ever saved.
    fn saving(&self) -> bool {
        self.path.is_some() && (self.unsaved || self.write.is_some())
    }
    fn notice(&self) -> &'static str {
        "Saving…"
    }
}

/// The saved names at `path`; none when the file does not exist.
fn read(path: &std::path::Path) -> Result<Vec<String>, String> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(parse(&String::from_utf8_lossy(&bytes))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}

/// `saved` after `names`, which are the more recent: distinct, at most
/// [`LIMIT`].
fn merge(names: &mut Vec<String>, saved: Vec<String>) {
    for name in saved {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names.truncate(LIMIT);
}

/// The names in a history file: one per line, blank and duplicate lines
/// skipped, at most [`LIMIT`]. Any text parses; unknown names do no harm,
/// since `M-x` orders only the commands it lists.
fn parse(text: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        if names.len() == LIMIT {
            break;
        }
        if !names.iter().any(|name| name == line) {
            names.push(line.to_owned());
        }
    }
    names
}

#[cfg(test)]
pub(super) mod tests;
