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
    let fixture = crate::test_fixtures::FixtureDir::new(&[("not-a-directory", b"existing file")]);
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
