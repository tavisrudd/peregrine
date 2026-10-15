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
mod tests {
    use super::*;
    fn finish(controller: &mut Controller) -> Result<PathBuf, String> {
        controller.job.as_mut().unwrap().wait_ready();
        controller.poll().unwrap()
    }

    #[test]
    fn diagnostic_write_suppression_does_not_escape_to_other_work() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[]);
        let mut controller = Controller::new(Some(fixture.path().join("exports")));
        assert!(!crate::event_trace::is_suppressed());
        controller.request("{}".into()).unwrap();
        assert!(!crate::event_trace::is_suppressed());
        let mut ordinary = WorkerJob::spawn("Ordinary worker after diagnostic dump", |_| {
            Ok(crate::event_trace::is_suppressed())
        });
        ordinary.wait_ready();
        assert!(!ordinary.poll().unwrap().unwrap());
        finish(&mut controller).unwrap();
        assert!(!crate::event_trace::is_suppressed());
    }

    #[test]
    fn disk_is_used_only_after_an_explicit_request_and_each_dump_is_exact() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[]);
        let directory = fixture.path().join("exports");
        let mut controller = Controller::new(Some(directory.clone()));
        assert!(!directory.exists());
        assert!(!controller.pending());
        assert!(controller.poll().is_none());
        assert!(!directory.exists());
        let json = "{\"version\":1,\"counts\":[1,2,3]}\n";
        controller.request(json.to_owned()).unwrap();
        assert!(controller.pending());
        assert!(controller
            .request("second queued request".into())
            .unwrap_err()
            .contains("already running"));
        let first = finish(&mut controller).unwrap();
        assert_eq!(fs::read_to_string(&first).unwrap(), json);
        assert!(!controller.pending());
        assert!(controller.poll().is_none());
        controller.request("{}\n".into()).unwrap();
        let second = finish(&mut controller).unwrap();
        assert_ne!(first, second);
        assert_eq!(fs::read_to_string(&first).unwrap(), json);
        assert_eq!(fs::read_to_string(&second).unwrap(), "{}\n");
    }

    #[test]
    fn existing_files_are_never_replaced_and_worker_errors_are_reported() {
        let fixture =
            crate::test_fixtures::FixtureDir::new(&[("not-a-directory", b"existing file")]);
        let path = fixture
            .path()
            .join(format!("interaction-stats-{}-1.json", std::process::id()));
        fs::write(&path, "preserve this export").unwrap();
        let mut controller = Controller::new(Some(fixture.path().to_owned()));
        controller.request("replacement".into()).unwrap();
        assert!(finish(&mut controller).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "preserve this export");
        let mut invalid = Controller::new(Some(fixture.path().join("not-a-directory/exports")));
        invalid.request("{}".into()).unwrap();
        assert!(finish(&mut invalid).is_err());
        assert!(!invalid.pending());
        assert_eq!(
            fs::read(fixture.path().join("not-a-directory")).unwrap(),
            b"existing file"
        );
    }

    #[test]
    fn missing_directory_is_explicit_and_idle_polling_allocates_nothing() {
        let mut controller = Controller::default();
        assert!(controller
            .request("{}".into())
            .unwrap_err()
            .contains("No state directory"));
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..1000 {
                assert!(!controller.pending());
                assert!(controller.poll().is_none());
            }
        });
        assert_eq!(allocations, 0);
    }
}
