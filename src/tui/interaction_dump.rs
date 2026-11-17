//! Explicit, worker-owned export of one current-process statistics snapshot.
//! Construction and idle polling never access disk; only request starts a write.
use super::interaction_collector::DumpSender;
use crate::worker::{WorkerJob, WorkerPermit};
use std::{
    fs::{self, File},
    io::{BufWriter, Write},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};

#[derive(Default)]
pub(super) struct Controller {
    directory: Option<PathBuf>,
    serial: u64,
    job: Option<WorkerJob<PathBuf>>,
    cancel: Option<RequestCancellation>,
}

#[derive(Clone, Default)]
pub(super) struct RequestCancellation(Arc<AtomicBool>);

impl RequestCancellation {
    pub(super) fn check(&self, permit: &WorkerPermit) -> Result<(), String> {
        permit.check()?;
        if self.0.load(Ordering::Acquire) {
            return Err("cancelled".to_owned());
        }
        Ok(())
    }

    pub(super) fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }
}

/// The collector owns the sink until it reports completion; the controller
/// worker retains the temporary path so a lost acknowledgement cleans it up.
pub(super) struct Transaction {
    writer: BufWriter<File>,
    cancelled: RequestCancellation,
    completion: mpsc::Sender<Result<(), String>>,
}
impl Transaction {
    #[cfg(test)]
    pub(super) fn for_test(
        temporary: PathBuf,
        completion: mpsc::Sender<Result<(), String>>,
    ) -> Self {
        fs::create_dir_all(temporary.parent().unwrap()).unwrap();
        Self {
            writer: BufWriter::new(File::create(temporary).unwrap()),
            cancelled: RequestCancellation::default(),
            completion,
        }
    }
    pub(super) fn cancellation(&self) -> RequestCancellation {
        self.cancelled.clone()
    }
    pub(super) fn writer(&mut self) -> &mut dyn Write {
        &mut self.writer
    }
    pub(super) fn finish(mut self, result: Result<(), String>, permit: &WorkerPermit) {
        let result = result.and_then(|()| {
            self.cancelled.check(permit)?;
            self.writer.flush().map_err(|error| error.to_string())?;
            self.cancelled.check(permit)?;
            Ok(())
        });
        let _ = self.completion.send(result);
    }
}

impl Controller {
    pub(super) fn new(directory: Option<PathBuf>) -> Self {
        Self {
            directory,
            serial: 0,
            job: None,
            cancel: None,
        }
    }

    pub(super) fn request(&mut self, sender: DumpSender) -> Result<(), String> {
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
        let cancelled = RequestCancellation::default();
        self.cancel = Some(cancelled.clone());
        let suppressed = crate::event_trace::suppress();
        self.job = Some(WorkerJob::spawn_waking(
            "Interaction statistics dump",
            move |permit| {
                #[cfg(test)]
                assert!(crate::event_trace::is_suppressed());
                permit.check()?;
                fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
                permit.check()?;
                let destination = directory.join(format!(
                    "interaction-stats-{}-{serial}.json",
                    std::process::id()
                ));
                let file = tempfile::Builder::new()
                    .prefix(".interaction-stats-")
                    .tempfile_in(&directory)
                    .map_err(|error| error.to_string())?;
                let (file, temporary) = file.into_parts();
                // Every exit, including unwind, tells the collector to stop.
                let _cancel =
                    std::mem::DropGuard::new(cancelled.clone(), |cancelled| cancelled.cancel());
                let (completion, receive) = mpsc::channel();
                let transaction = Transaction {
                    writer: BufWriter::new(file),
                    cancelled: cancelled.clone(),
                    completion,
                };
                permit.check()?;
                sender.send(transaction)?;
                loop {
                    permit.check()?;
                    match receive.recv_timeout(Duration::from_millis(25)) {
                        Ok(result) => {
                            result?;
                            cancelled.check(permit)?;
                            temporary
                                .persist_noclobber(&destination)
                                .map_err(|error| error.to_string())?;
                            return Ok(destination);
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(mpsc::RecvTimeoutError::Disconnected) => {
                            return Err("Interaction trace collector stopped".to_owned());
                        }
                    }
                }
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
        self.cancel = None;
        Some(result)
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        if let Some(cancel) = &self.cancel {
            cancel.cancel();
        }
    }
}

#[cfg(test)]
mod tests;
