use super::*;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_FIXTURE: AtomicU64 = AtomicU64::new(0);
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let path = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join(".cache/peregrine/tests")
            .join(format!(
                "editor-test-{}-{}",
                std::process::id(),
                NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed)
            ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn waiting_provider_preserves_exact_location_without_blocking_owner_poll() {
    use std::{fs::OpenOptions, io::Write, os::unix::fs::OpenOptionsExt, time::Instant};

    let fixture = Fixture::new();
    let script = fixture.0.join("editor.sh");
    let path = fixture.0.join("source file.org");
    let arguments = fixture.0.join("arguments");
    let release = fixture.0.join("release");
    let ready = fixture.0.join("ready");
    std::fs::write(&path, "* Source\n").unwrap();
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&release)
            .status()
            .unwrap()
            .success(),
        "could not create editor release FIFO"
    );
    // Existence acknowledges a complete payload, not an opened empty file.
    std::fs::write(
        &script,
        format!(
            "printf '%s\\n' \"$@\" > '{}.pending' && mv '{}.pending' '{}' && printf ready > '{}.pending' && mv '{}.pending' '{}' && IFS= read -r released < '{}' && test \"$released\" = release && exit 4\n",
            arguments.display(),
            arguments.display(),
            arguments.display(),
            ready.display(),
            ready.display(),
            ready.display(),
            release.display()
        ),
    )
    .unwrap();
    let provider = Provider::capture(
        |key| match key {
            "PERE_EDITOR" => Some(format!("sh '{}'", script.display())),
            "FZFX_EDITOR_HANDLE_POS_ARGS_LIKE" => Some("emacs".into()),
            _ => None,
        },
        Settings {
            terminal: Some(TerminalUse::None),
            completion: Some(Completion::Await),
            describe: false,
        },
    )
    .unwrap();
    let mut controller = Controller::new(Ok(provider));
    controller
        .start(Request {
            path: path.clone(),
            line: 9,
            column: 4,
        })
        .unwrap();
    let mut output = super::super::super::presenter::UiOutput::stdout();
    // The former fixture shared one five-second deadline across preparation,
    // child startup, the held-child interval and result collection. These
    // gates make that ordering explicit; acknowledgement, not elapsed time,
    // establishes each phase.
    let preparation_watchdog = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(update) = controller.poll(&mut output).unwrap() {
            panic!(
                "editor preparation failed before launch: {:?}",
                update.result
            );
        }
        if controller.preparing.is_none() {
            break;
        }
        assert!(
            Instant::now() < preparation_watchdog,
            "editor preparation publication stalled"
        );
        std::thread::yield_now();
    }
    assert!(controller.running.is_some(), "editor child was not started");
    assert!(!controller.terminal_owned());
    let expected = format!("+9:4\n{}\n", path.display());
    let child_watchdog = Instant::now() + Duration::from_secs(5);
    while !ready.is_file() {
        assert!(
            Instant::now() < child_watchdog,
            "editor child did not acknowledge complete arguments"
        );
        std::thread::yield_now();
    }
    assert_eq!(std::fs::read_to_string(&arguments).unwrap(), expected);
    assert_eq!(std::fs::read_to_string(&ready).unwrap(), "ready");
    assert!(controller.running.as_ref().unwrap().poll().is_none());
    assert!(!controller.terminal_owned());
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..32 {
            assert!(controller.poll(&mut output).unwrap().is_none());
        }
    });
    assert_eq!(allocations, 0);
    let release_watchdog = Instant::now() + Duration::from_secs(5);
    let mut release_writer = loop {
        match OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&release)
        {
            Ok(writer) => break writer,
            Err(error) if error.raw_os_error() == Some(libc::ENXIO) => {
                assert!(
                    Instant::now() < release_watchdog,
                    "editor child did not open the release FIFO"
                );
                std::thread::yield_now();
            }
            Err(error) => panic!("could not open editor release FIFO: {error}"),
        }
    };
    release_writer.write_all(b"release\n").unwrap();
    let result_watchdog = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(result) = controller.running.as_ref().unwrap().poll() {
            controller.result = Some(result);
            break;
        }
        assert!(
            Instant::now() < result_watchdog,
            "editor result publication stalled"
        );
        std::thread::yield_now();
    }
    let result = controller.poll(&mut output).unwrap().unwrap();
    assert!(!result.resumed);
    assert!(result.result.unwrap_err().contains("status 4"));
    assert!(!controller.pending());
}

#[test]
fn cancelled_background_request_reaps_its_owned_process() {
    let fixture = Fixture::new();
    let script = fixture.0.join("editor.sh");
    let source = fixture.0.join("source.org");
    let pid_file = fixture.0.join("pid");
    std::fs::write(&source, "* Source\n").unwrap();
    std::fs::write(
        &script,
        format!(
            "echo $$ > '{}'; while :; do sleep 1; done\n",
            pid_file.display()
        ),
    )
    .unwrap();
    let provider = Provider::capture(
        |key| (key == "PERE_EDITOR").then(|| format!("sh '{}'", script.display())),
        Settings {
            terminal: Some(TerminalUse::None),
            completion: Some(Completion::Await),
            describe: false,
        },
    )
    .unwrap();
    let mut controller = Controller::new(Ok(provider));
    controller
        .start(Request {
            path: source,
            line: 1,
            column: 1,
        })
        .unwrap();
    let mut output = super::super::super::presenter::UiOutput::stdout();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let pid = super::super::tests::link_handoff::wait_for_pid(&pid_file, deadline, || {
        assert!(controller.poll(&mut output).unwrap().is_none());
    })
    .unwrap();
    controller.cancel();
    assert!(!controller.pending());
    loop {
        // SAFETY: signal zero only inspects this test's recorded child PID.
        if unsafe { libc::kill(pid, 0) } < 0 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "cancelled editor was not reaped"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn completion_and_terminal_declarations_are_independent_and_validated() {
    for (terminal, completion, expected) in [
        (TerminalUse::None, Completion::Detached, Policy::Detached),
        (
            TerminalUse::None,
            Completion::Await,
            Policy::BackgroundAwait,
        ),
        (
            TerminalUse::Session,
            Completion::Await,
            Policy::TerminalSession,
        ),
    ] {
        assert_eq!(
            Settings {
                terminal: Some(terminal),
                completion: Some(completion),
                describe: false,
            }
            .policy(Policy::TerminalSession),
            Ok(expected)
        );
    }
    assert!(Settings {
        terminal: Some(TerminalUse::Session),
        completion: Some(Completion::Detached),
        describe: false,
    }
    .policy(Policy::Detached)
    .is_err());
    assert_eq!(
        Settings::default().policy(Policy::TerminalSession),
        Ok(Policy::TerminalSession)
    );
    assert_eq!(
        Settings::default().policy(Policy::Detached),
        Ok(Policy::Detached)
    );
}
