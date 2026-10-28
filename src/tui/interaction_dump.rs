//! Explicit, worker-owned export of one current-process statistics snapshot.
//! Construction and idle polling never access disk; only request starts a write.
use crate::worker::WorkerJob;
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::PathBuf,
};

#[derive(Default)]
pub(super) struct Controller {
    directory: Option<PathBuf>,
    serial: u64,
    job: Option<WorkerJob<PathBuf>>,
}

impl Controller {
    pub(super) fn new(directory: Option<PathBuf>) -> Self {
        Self {
            directory,
            ..Self::default()
        }
    }

    pub(super) fn request(&mut self, json: String) -> Result<(), String> {
        if self.pending() {
            return Err("An interaction statistics dump is already running".to_owned());
        }
        let directory = self
            .directory
            .clone()
            .ok_or("No state directory is available for an interaction statistics dump")?;
        self.serial = self
            .serial
            .checked_add(1)
            .ok_or("Interaction statistics dump serial exhausted")?;
        let serial = self.serial;
        // Export is a diagnostic producer, including its completion notification.
        // Worker capture carries suppression; the caller's tracing resumes below.
        let suppressed = crate::event_trace::suppress();
        self.job = Some(WorkerJob::spawn_waking(
            "Interaction statistics dump",
            move |permit| {
                #[cfg(test)]
                assert!(crate::event_trace::is_suppressed());
                permit.check()?;
                fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
                permit.check()?;
                let path = directory.join(format!(
                    "interaction-stats-{}-{serial}.json",
                    std::process::id()
                ));
                let mut file = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&path)
                    .map_err(|error| error.to_string())?;
                let written = (|| {
                    for chunk in json.as_bytes().chunks(64 * 1024) {
                        permit.check()?;
                        file.write_all(chunk).map_err(|error| error.to_string())?;
                    }
                    permit.check()?;
                    file.flush().map_err(|error| error.to_string())?;
                    permit.check()?;
                    Ok::<(), String>(())
                })();
                drop(file);
                if written.is_err() {
                    let _ = fs::remove_file(&path);
                }
                written?;
                Ok(path)
            },
        ));
        drop(suppressed);
        Ok(())
    }

    pub(super) fn pending(&self) -> bool {
        self.job.is_some()
    }

    pub(super) fn poll(&mut self) -> Option<Result<PathBuf, String>> {
        let result = self.job.as_ref()?.poll()?;
        self.job = None;
        Some(result)
    }
}

#[cfg(test)]
mod tests;
