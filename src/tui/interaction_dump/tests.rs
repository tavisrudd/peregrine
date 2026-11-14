use super::super::interaction_collector::tests::test_dump_sender;
use super::*;

fn finish(controller: &mut Controller) -> Result<PathBuf, String> {
    controller.job.as_mut().unwrap().wait_ready();
    controller.poll().unwrap()
}
fn request(controller: &mut Controller) -> mpsc::Receiver<Transaction> {
    let (sender, receiver) = test_dump_sender();
    controller.request(sender).unwrap();
    receiver
}
struct PendingTransaction {
    fixture: crate::test_fixtures::FixtureDir,
    controller: Controller,
    transaction: Transaction,
    temporary: PathBuf,
    destination: PathBuf,
}

fn pending_transaction() -> PendingTransaction {
    let fixture = crate::test_fixtures::FixtureDir::new(&[]);
    let mut controller = Controller::new(Some(fixture.path().to_owned()));
    let transaction = request(&mut controller).recv().unwrap();
    let temporary = fs::read_dir(fixture.path())
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let destination = fixture
        .path()
        .join(format!("interaction-stats-{}-1.json", std::process::id()));
    PendingTransaction {
        fixture,
        controller,
        transaction,
        temporary,
        destination,
    }
}

fn write(receiver: mpsc::Receiver<Transaction>, json: &str) {
    let mut transaction = receiver.recv().unwrap();
    transaction.writer().write_all(json.as_bytes()).unwrap();
    transaction.finish(Ok(()), &WorkerPermit::for_test());
}

#[test]
fn diagnostic_write_suppression_does_not_escape_to_other_work() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[]);
    let mut controller = Controller::new(Some(fixture.path().join("exports")));
    assert!(!crate::event_trace::is_suppressed());
    let receiver = request(&mut controller);
    let mut ordinary = WorkerJob::spawn("Ordinary worker after diagnostic dump", |_| {
        Ok(crate::event_trace::is_suppressed())
    });
    ordinary.wait_ready();
    assert!(!ordinary.poll().unwrap().unwrap());
    write(receiver, "{}");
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
    let json = "{\"version\":1,\"counts\":[1,2,3]}\n";
    let receiver = request(&mut controller);
    assert!(controller.pending());
    let (sender, _) = test_dump_sender();
    assert!(
        controller
            .request(sender)
            .unwrap_err()
            .contains("already running")
    );
    write(receiver, json);
    let first = finish(&mut controller).unwrap();
    assert_eq!(fs::read_to_string(&first).unwrap(), json);
    assert!(!controller.pending());
    assert!(controller.poll().is_none());
    let receiver = request(&mut controller);
    write(receiver, "{}\n");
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
    let mut controller = Controller::new(Some(fixture.path().to_owned()));
    let receiver = request(&mut controller);
    let mut transaction = receiver.recv().unwrap();
    transaction.writer().write_all(b"replacement").unwrap();
    fs::write(&path, "preserve this export").unwrap();
    transaction.finish(Ok(()), &WorkerPermit::for_test());
    assert!(finish(&mut controller).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), "preserve this export");
    let mut invalid = Controller::new(Some(fixture.path().join("not-a-directory/exports")));
    let _receiver = request(&mut invalid);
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
    let (sender, _) = test_dump_sender();
    assert!(
        controller
            .request(sender)
            .unwrap_err()
            .contains("No state directory")
    );
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..1000 {
            assert!(!controller.pending());
            assert!(controller.poll().is_none());
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn dropped_request_removes_its_unpublished_file() {
    let PendingTransaction {
        fixture: _fixture,
        mut controller,
        mut transaction,
        temporary,
        destination,
    } = pending_transaction();
    transaction.writer().write_all(b"partial").unwrap();
    assert!(temporary.exists());
    assert!(!destination.exists());
    let job = controller.job.take().unwrap();
    drop(controller);
    transaction.finish(Ok(()), &WorkerPermit::for_test());
    let _ = job.wait_result();
    assert!(!temporary.exists());
    assert!(!destination.exists());
}

#[cfg(target_os = "linux")]
#[test]
fn write_and_flush_failures_remove_the_private_file() {
    for bytes in [1, 16384] {
        let PendingTransaction {
            fixture: _fixture,
            mut controller,
            mut transaction,
            temporary,
            ..
        } = pending_transaction();
        transaction.writer = BufWriter::new(
            std::fs::OpenOptions::new()
                .write(true)
                .open("/dev/full")
                .unwrap(),
        );
        let result = transaction
            .writer()
            .write_all(&vec![b'x'; bytes])
            .map_err(|error| error.to_string());
        transaction.finish(result, &WorkerPermit::for_test());
        assert!(finish(&mut controller).is_err());
        assert!(!temporary.exists());
    }
}

#[test]
fn abandoned_sink_and_cancel_after_flush_remove_the_temporary_file() {
    for after_flush in [false, true] {
        let PendingTransaction {
            fixture,
            mut controller,
            mut transaction,
            temporary,
            ..
        } = pending_transaction();
        transaction.writer().write_all(b"data").unwrap();
        if after_flush {
            transaction.writer().flush().unwrap();
            let job = controller.job.take().unwrap();
            drop(controller);
            transaction.finish(Ok(()), &WorkerPermit::for_test());
            let _ = job.wait_result();
        } else {
            drop(transaction);
            assert!(finish(&mut controller).is_err());
        }
        assert!(!temporary.exists());
        assert_eq!(fs::read_dir(fixture.path()).unwrap().count(), 0);
    }
}
