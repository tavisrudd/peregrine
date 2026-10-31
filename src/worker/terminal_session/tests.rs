use super::*;
use crate::worker::{WorkerJob, CHILD_POLL};
use std::thread;
use std::{
    io::{Read, Write},
    os::fd::{AsRawFd, FromRawFd},
};

fn released_terminal() -> (ReleasedTerminal, TerminalReclaim) {
    ReleasedTerminal::new(crate::worker::TerminalRelease::new())
}

fn sigttou_blocked() -> bool {
    // SAFETY: pthread_sigmask initializes local storage; sigismember reads it.
    unsafe {
        let mut current: libc::sigset_t = std::mem::zeroed();
        assert_eq!(
            libc::pthread_sigmask(libc::SIG_SETMASK, std::ptr::null(), &mut current),
            0
        );
        libc::sigismember(&current, libc::SIGTTOU) == 1
    }
}

fn assert_termios_eq(actual: &TerminalAttributes, expected: &TerminalAttributes) {
    assert_eq!(actual.input_modes, expected.input_modes);
    assert_eq!(actual.output_modes, expected.output_modes);
    assert_eq!(actual.control_modes, expected.control_modes);
    assert_eq!(actual.local_modes, expected.local_modes);
    // Debug prints every index; rustix does not expose the underlying array.
    assert_eq!(
        format!("{:?}", actual.special_codes),
        format!("{:?}", expected.special_codes)
    );
    assert_eq!(actual.input_speed(), expected.input_speed());
    assert_eq!(actual.output_speed(), expected.output_speed());
}

/// Runs only in a fresh, single-test process with its own slave PTY.
#[test]
fn terminal_fixture() {
    let Some(scenario) = std::env::var_os("PERE_WORKER_TERMINAL_FIXTURE") else {
        return;
    };
    // SAFETY: this disposable child owns its process/session; descriptor 0
    // is the fresh slave PTY, never the user's controlling terminal.
    unsafe {
        assert!(libc::setsid() > 0);
        assert_eq!(libc::ioctl(libc::STDIN_FILENO, libc::TIOCSCTTY, 0), 0);
    }
    let tty = File::open("/dev/tty").unwrap();
    let mut attributes = read_termios(&tty).unwrap();
    attributes.set_speed(19_200).unwrap();
    set_termios_unmasked(&tty, &attributes).unwrap();
    let original = read_termios(&tty).unwrap();
    assert_eq!(original.input_speed(), 19_200);
    assert_eq!(original.output_speed(), 19_200);
    let emergency = if scenario == "emergency" {
        use std::os::fd::AsFd;
        Some(TerminalSnapshot::capture(tty.as_fd()).unwrap())
    } else {
        None
    };
    // This isolated fixture exercises the worker protocol after release.
    let (grant, reclaim) = released_terminal();
    let cancel = scenario == "cancel" || scenario == "raw-cancel";
    let emergency_mode = scenario == "emergency";
    let expected = scenario.clone();
    let mut job = WorkerJob::spawn_service("Terminal fixture child", move |permit| {
        if scenario == "blocked-mask" {
            // SAFETY: only this disposable worker thread's mask changes.
            unsafe {
                let mut mask: libc::sigset_t = std::mem::zeroed();
                libc::sigemptyset(&mut mask);
                libc::sigaddset(&mut mask, libc::SIGTTOU);
                assert_eq!(
                    libc::pthread_sigmask(libc::SIG_BLOCK, &mask, std::ptr::null_mut()),
                    0
                );
            }
        }
        let before = sigttou_blocked();
        let mut command = Command::new("/bin/sh");
        command.arg("-c").arg(match scenario.to_str().unwrap() {
            "read" => "read value; test \"$value\" = hello || exit 7; printf 'CHILD_READ_OK\\n'",
            "short" | "short-handoff-failure" | "blocked-mask" => "printf 'SHORT_CHILD_OK\\n'",
            "stopped" => "kill -STOP $$; printf 'STOPPED_CHILD_RESUMED\\n'",
            "raw-cancel" | "raw-panic" | "emergency" => "stty raw -echo; sleep 30 & wait",
            "raw-crash" => "ulimit -c 0; stty raw -echo; kill -ABRT $$",
            _ => "sleep 30 & wait",
        });
        if scenario == "spawn-failure" {
            command = Command::new("/pere-terminal-fixture-missing-executable");
        }
        PANIC_AFTER_HANDOFF.set(scenario == "panic");
        PANIC_WHEN_RAW.set(scenario == "raw-panic");
        SHORT_HANDOFF_FAILURE.set(scenario == "short-handoff-failure");
        FAIL_HANDOFF.set(scenario == "handoff-failure");
        let limit = (scenario == "deadline").then_some(Duration::from_millis(40));
        let outcome = permit.run_terminal(&mut command, grant, limit);
        assert_eq!(
            sigttou_blocked(),
            before,
            "worker signal mask must be restored"
        );
        Ok(outcome.map_err(|error| error.to_string()))
    });
    if cancel || emergency_mode {
        let until = Instant::now() + Duration::from_secs(5);
        // SAFETY: observing this fixture's live terminal/process group.
        while unsafe { libc::tcgetpgrp(0) == libc::getpgrp() }
            || ((expected == "raw-cancel" || emergency_mode)
                && read_termios(&tty)
                    .unwrap()
                    .local_modes
                    .contains(rustix::termios::LocalModes::ICANON))
        {
            assert!(
                Instant::now() < until,
                "child never acquired foreground/raw mode"
            );
            thread::sleep(CHILD_POLL);
        }
        if emergency_mode {
            super::super::kill_child_groups();
            // No worker join precedes this emergency restoration.
            emergency.unwrap().restore().unwrap();
            assert_termios_eq(&read_termios(&tty).unwrap(), &original);
            assert_eq!(unsafe { libc::tcgetpgrp(0) }, unsafe { libc::getpgrp() });
        } else {
            job.control.cancel();
        }
    }
    job.wait_ready();
    let result = job.poll().unwrap();
    match expected.to_str().unwrap() {
        "read" | "short" | "short-handoff-failure" | "blocked-mask" | "stopped" => {
            assert!(matches!(result, Ok(Ok(Ended::Exited(status))) if status.success()))
        }
        "cancel" | "raw-cancel" => assert!(matches!(result, Ok(Ok(Ended::Cancelled)))),
        "deadline" => assert!(matches!(result, Ok(Ok(Ended::TimedOut)))),
        "panic" | "raw-panic" => assert!(result.unwrap_err().contains("panicked")),
        "raw-crash" | "emergency" => {
            assert!(matches!(result, Ok(Ok(Ended::Exited(status))) if !status.success()))
        }
        _ => assert!(matches!(result, Ok(Err(_)))),
    }
    assert!(reclaim.restored().unwrap());
    assert_termios_eq(&read_termios(&tty).unwrap(), &original);
    // SAFETY: this disposable process still owns the same controlling PTY.
    assert_eq!(unsafe { libc::tcgetpgrp(0) }, unsafe { libc::getpgrp() });
    println!("TERMINAL_RESTORED_OK");
}

#[test]
fn inherited_terminal_reads_and_cleanup_survive_all_exit_paths() {
    for scenario in [
        "read",
        "short",
        "short-handoff-failure",
        "blocked-mask",
        "stopped",
        "deadline",
        "cancel",
        "raw-cancel",
        "raw-crash",
        "raw-panic",
        "emergency",
        "panic",
        "spawn-failure",
        "handoff-failure",
    ] {
        let mut master = -1;
        let mut slave = -1;
        // SAFETY: openpty initializes the two owned descriptors. No user
        // terminal is involved, and File takes ownership exactly once.
        assert_eq!(
            unsafe {
                libc::openpty(
                    &mut master,
                    &mut slave,
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    std::ptr::null(),
                )
            },
            0
        );
        let mut master = unsafe { File::from_raw_fd(master) };
        let slave = unsafe { File::from_raw_fd(slave) };
        // SAFETY: fcntl only changes this fixture's master descriptor.
        unsafe {
            let flags = libc::fcntl(master.as_raw_fd(), libc::F_GETFL);
            assert!(flags >= 0);
            assert_eq!(
                libc::fcntl(master.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK),
                0
            );
        }
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "worker::terminal_session::tests::terminal_fixture",
                "--nocapture",
            ])
            .env("PERE_WORKER_TERMINAL_FIXTURE", scenario)
            .stdin(Stdio::from(slave.try_clone().unwrap()))
            .stdout(Stdio::from(slave.try_clone().unwrap()))
            .stderr(Stdio::from(slave));
        // The fresh test process calls setsid before any terminal work.
        // Its PID becomes its group ID; no caller/user group is signalled.
        let mut child = OwnedChild::new(command.spawn().unwrap());
        master.write_all(b"hello\n").unwrap();
        let until = Instant::now() + Duration::from_secs(8);
        let mut output = Vec::new();
        let mut bytes = [0; 4096];
        loop {
            match master.read(&mut bytes) {
                Ok(length) => output.extend_from_slice(&bytes[..length]),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) if error.raw_os_error() == Some(libc::EIO) => {}
                other => panic!("fixture tty read failed: {other:?}"),
            }
            if child.leader_exited() {
                break;
            }
            assert!(
                Instant::now() < until,
                "{scenario}: {}",
                String::from_utf8_lossy(&output)
            );
            thread::sleep(CHILD_POLL);
        }
        let status = child.finish().unwrap();
        // Drain bytes emitted immediately before the final exit.
        while let Ok(length) = master.read(&mut bytes) {
            if length == 0 {
                break;
            }
            output.extend_from_slice(&bytes[..length]);
        }
        let output = String::from_utf8_lossy(&output);
        assert!(status.success(), "{scenario}: {output}");
        assert!(
            output.contains("TERMINAL_RESTORED_OK"),
            "{scenario}: {output}"
        );
        if scenario == "read" {
            assert!(output.contains("CHILD_READ_OK"));
        }
    }
}

#[test]
fn an_unstarted_grant_acknowledges_without_touching_terminal_state() {
    let (grant, reclaim) = released_terminal();
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..1024 {
            assert!(!reclaim.restored().unwrap());
        }
    });
    assert_eq!(allocations, 0);
    drop(grant);
    assert!(reclaim.restored().unwrap());
}

#[test]
fn failed_restoration_stays_failed_after_the_session_is_dropped() {
    let (grant, reclaim) = released_terminal();
    let mut session = Session::new(grant);
    let (_master, slave) = crate::test_fixtures::open_test_pty(libc::winsize {
        ws_row: 24,
        ws_col: 80,
        ws_xpixel: 0,
        ws_ypixel: 0,
    });
    session.terminal = Some(TerminalSnapshot {
        tty: File::open("/dev/null").unwrap(),
        foreground: rustix::process::getpgrp(),
        termios: read_termios(&slave).unwrap(),
    });
    assert!(session.restore().is_err());
    assert!(reclaim.restored().is_err());
    assert!(session.restore().is_ok());
    assert!(reclaim.restored().is_err());
    drop(session);
    assert!(reclaim.restored().is_err());
}

#[test]
fn terminal_operations_retry_interruptions_and_return_other_errors() {
    let mut calls = 0;
    retry_interrupted(|| {
        calls += 1;
        if calls < 3 {
            Err(io::ErrorKind::Interrupted.into())
        } else {
            Ok(())
        }
    })
    .unwrap();
    assert_eq!(calls, 3);
    let error = retry_interrupted(|| Err(io::ErrorKind::PermissionDenied.into())).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
}
