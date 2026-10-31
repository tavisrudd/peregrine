use super::*;
use std::collections::HashMap;

fn launch(vars: &[(&str, &str)]) -> EditorLaunch {
    let vars: HashMap<String, String> = vars
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();
    editor_launch(
        |name| vars.get(name).cloned(),
        Path::new("/work/notes.org"),
        12,
        3,
    )
    .unwrap()
}

fn argv(launch: &EditorLaunch) -> Vec<String> {
    std::iter::once(launch.command.get_program())
        .chain(launch.command.get_args())
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect()
}

#[test]
fn shell_words_follow_quoting_rules() {
    assert_eq!(
        shell_words("emacsclient -a '' -c").unwrap(),
        ["emacsclient", "-a", "", "-c"]
    );
    assert_eq!(
        shell_words(r#"  "/opt/My Editor/bin/ed"  --flag=a\ b "x\"y\$z\q" "#).unwrap(),
        ["/opt/My Editor/bin/ed", "--flag=a b", r#"x"y$z\q"#]
    );
    assert_eq!(shell_words("a'b'\"c\"d").unwrap(), ["abcd"]);
    assert_eq!(
        shell_words("vim \\\n -u NONE").unwrap(),
        ["vim", "-u", "NONE"]
    );
    assert_eq!(shell_words("vim\\\n").unwrap(), ["vim"]);
    assert_eq!(shell_words("a\\\nb").unwrap(), ["ab"]);
    assert_eq!(shell_words("vim '' \\ ").unwrap(), ["vim", "", " "]);
    assert_eq!(shell_words("   ").unwrap(), Vec::<String>::new());
    assert!(shell_words("vim 'open").is_err());
    assert!(shell_words("vim \"open").is_err());
    assert!(shell_words("vim \\").is_err());
}

#[test]
fn blank_editor_variables_count_as_unset() {
    let editor = launch(&[
        ("PERE_EDITOR", ""),
        ("FZFX_EDITOR", "  "),
        ("EDITOR", "nvim"),
    ]);
    assert_eq!(
        argv(&editor),
        ["nvim", "+call cursor(12,3)", "/work/notes.org"]
    );
    assert_eq!(editor.policy, editor::Policy::TerminalSession);
    let default = launch(&[("PERE_EDITOR", ""), ("EDITOR", "")]);
    assert_eq!(
        argv(&default),
        ["emacsclient", "--no-wait", "+12:3", "/work/notes.org"]
    );
    assert_eq!(default.policy, editor::Policy::Detached);
    let styled = launch(&[("EDITOR", "nano"), ("FZFX_EDITOR_HANDLE_POS_ARGS_LIKE", "")]);
    assert_eq!(argv(&styled), ["nano", "+12,3", "/work/notes.org"]);
}

#[test]
fn quoted_editor_arguments_survive() {
    let editor = launch(&[("PERE_EDITOR", "emacsclient -a '' -t")]);
    assert_eq!(
        argv(&editor),
        ["emacsclient", "-a", "", "-t", "+12:3", "/work/notes.org"]
    );
    assert_eq!(editor.policy, editor::Policy::TerminalSession);
    let quoted = launch(&[("PERE_EDITOR", "'/opt/my editors/vim' -u NONE")]);
    assert_eq!(
        argv(&quoted),
        [
            "/opt/my editors/vim",
            "-u",
            "NONE",
            "+call cursor(12,3)",
            "/work/notes.org"
        ]
    );
    let broken = editor_launch(
        |name| (name == "PERE_EDITOR").then(|| "vim 'x".to_owned()),
        Path::new("/work/notes.org"),
        1,
        1,
    );
    assert!(broken.is_err());
}

#[test]
fn editor_defaults_separate_terminal_use_from_waiting() {
    use editor::{default_policy, Policy};
    let words = |args: &[&str]| args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
    for (program, arguments, policy) in [
        ("emacsclient", vec!["-n"], Policy::Detached),
        ("emacsclient", vec!["-c"], Policy::BackgroundAwait),
        ("emacsclient", vec!["-n", "-nw"], Policy::TerminalSession),
        ("code", vec![], Policy::Detached),
        ("code", vec!["--wait"], Policy::BackgroundAwait),
        ("gvim", vec!["-f"], Policy::BackgroundAwait),
        ("gvim", vec![], Policy::Detached),
        ("my-editor", vec![], Policy::TerminalSession),
    ] {
        assert_eq!(default_policy(program, &words(&arguments)), policy);
    }
    let code = launch(&[("EDITOR", "code -r")]);
    assert_eq!(
        argv(&code),
        ["code", "-r", "--goto", "/work/notes.org:12:3"]
    );
    assert_eq!(code.policy, Policy::Detached);
}

#[cfg(unix)]
pub(super) mod link_handoff {
    use super::*;
    use crate::worker::{WorkerJob, WorkerPermit};
    use std::{
        fs,
        sync::{
            atomic::{AtomicUsize, Ordering},
            mpsc,
        },
        time::{Duration, Instant},
    };

    static NEXT_FIXTURE: AtomicUsize = AtomicUsize::new(0);

    struct Fixture(PathBuf);

    impl Fixture {
        fn new(name: &str) -> Self {
            let id = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!(
                "pere-link-handoff-{name}-{}-{id}",
                std::process::id()
            ));
            fs::create_dir_all(&root).unwrap();
            Self(root)
        }

        fn path(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }

        fn script(&self, name: &str, body: &str) -> PathBuf {
            let path = self.path(name);
            let staging = self.path(&format!("{name}.pending"));
            // A parallel fork can inherit even a CLOEXEC writer until its
            // exec, keeping the script ETXTBSY after fs::write returns.
            // Open the writer only in a child and await its exit: sibling
            // test threads cannot inherit that descriptor. Rename also
            // leaves any readers/writers of a previous publication alone.
            assert!(Command::new("/bin/sh")
                .args(["-c", "printf '%s' \"$1\" > \"$2\"", "pere-script"])
                .arg(format!("#!/bin/sh\n{body}\n"))
                .arg(&staging)
                .status()
                .unwrap()
                .success());
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&staging, fs::Permissions::from_mode(0o700)).unwrap();
            fs::rename(staging, &path).unwrap();
            path
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn script_publication_replaces_an_inode_with_an_inherited_writer() {
        use std::io::{BufRead, BufReader, Write};

        struct Holder(std::process::Child);
        impl Drop for Holder {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        let fixture = Fixture::new("script-publication");
        let path = fixture.script("client", "exit 17");
        let writer = fs::OpenOptions::new().write(true).open(&path).unwrap();
        // Extend the parallel fork-to-exec window deterministically: a
        // sibling child retains the parent's writer as stderr until released.
        let mut holder = Holder(
            Command::new("/bin/sh")
                .args(["-c", "printf 'ready\\n'; read -r release"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::from(writer.try_clone().unwrap()))
                .spawn()
                .unwrap(),
        );
        let mut ready = String::new();
        BufReader::new(holder.0.stdout.take().unwrap())
            .read_line(&mut ready)
            .unwrap();
        assert_eq!(ready, "ready\n");
        drop(writer);
        // Closing the parent writer is insufficient while its inherited
        // open-file description remains alive in the sibling child.
        assert_eq!(
            Command::new(&path).status().unwrap_err().raw_os_error(),
            Some(libc::ETXTBSY)
        );
        assert_eq!(fixture.script("client", "exit 23"), path);
        assert_eq!(Command::new(&path).status().unwrap().code(), Some(23));
        writeln!(holder.0.stdin.take().unwrap(), "release").unwrap();
        assert!(holder.0.wait().unwrap().success());
    }

    fn wait_for(path: &Path) {
        let due = Instant::now() + Duration::from_secs(5);
        while !path.exists() && Instant::now() < due {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(path.exists(), "{} was not created", path.display());
    }

    /// A PID is published only when its terminating newline is visible.
    pub(in crate::tui::external) fn wait_for_pid(
        path: &Path,
        deadline: Instant,
        mut pending: impl FnMut(),
    ) -> Result<libc::pid_t, String> {
        loop {
            let contents = match fs::read(path) {
                Ok(contents) => Some(contents),
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(error) => return Err(format!("reading {}: {error}", path.display())),
            };
            let diagnostic = |reason: &str| {
                format!(
                    "{reason}: {} (last contents: {:?})",
                    path.display(),
                    contents.as_deref().map(String::from_utf8_lossy)
                )
            };
            if let Some(bytes) = contents.as_deref() {
                if bytes.contains(&b'\n') {
                    let pid = bytes.strip_suffix(b"\n").and_then(|digits| {
                        if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
                            return None;
                        }
                        std::str::from_utf8(digits)
                            .ok()?
                            .parse::<libc::pid_t>()
                            .ok()
                            .filter(|pid| *pid > 0)
                    });
                    return pid.ok_or_else(|| diagnostic("invalid completed PID"));
                }
            }
            if Instant::now() >= deadline {
                return Err(diagnostic("timed out waiting for complete PID"));
            }
            pending();
            std::thread::yield_now();
        }
    }

    #[test]
    fn complete_pid_wait_reports_missing_and_incomplete_publication() {
        let fixture = Fixture::new("pid-timeout");
        let path = fixture.path("pid");
        for contents in [None, Some(""), Some("12"), Some("12345")] {
            if let Some(contents) = contents {
                fs::write(&path, contents).unwrap();
            }
            let error = wait_for_pid(&path, Instant::now(), || {
                panic!("an expired wait must not remain pending")
            })
            .unwrap_err();
            assert!(error.contains("timed out waiting for complete PID"));
            assert!(error.contains(path.to_str().unwrap()));
            let expected = format!("{:?}", contents);
            assert!(error.contains(&format!("last contents: {expected}")));
        }
    }

    #[test]
    fn complete_pid_wait_rejects_malformed_completed_publication() {
        let fixture = Fixture::new("pid-invalid");
        let path = fixture.path("pid");
        let overflow = format!("{}0\n", libc::pid_t::MAX);
        for contents in [
            b"\n".as_slice(),
            b"0\n",
            b"-1\n",
            b"+1\n",
            b"12x\n",
            b"1\n2\n",
            b"12\ntrailing",
            b"\xff\n",
            overflow.as_bytes(),
        ] {
            fs::write(&path, contents).unwrap();
            let error = wait_for_pid(&path, Instant::now(), || {
                panic!("completed malformed data must fail immediately")
            })
            .unwrap_err();
            assert!(error.contains("invalid completed PID"));
            assert!(error.contains(path.to_str().unwrap()));
            assert!(error.contains(&format!(
                "last contents: {:?}",
                Some(String::from_utf8_lossy(contents))
            )));
        }
    }

    #[test]
    fn complete_pid_wait_holds_empty_and_partial_publications() {
        use std::io::Write;
        let fixture = Fixture::new("pid-publication");
        let path = fixture.path("pid");
        let mut writer = fs::File::create(&path).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let remaining = || deadline.saturating_duration_since(Instant::now());
        let (pending_tx, pending_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel();
        let (result_tx, result_rx) = mpsc::channel();
        std::thread::scope(|scope| {
            let reader_path = path.clone();
            scope.spawn(move || {
                let result = wait_for_pid(&reader_path, deadline, || {
                    pending_tx.send(()).unwrap();
                    resume_rx
                        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                        .expect("writer releases the next publication stage");
                });
                result_tx.send(result).unwrap();
            });
            // Each acknowledgement follows an actual incomplete read. The
            // writer cannot advance until that read has remained pending.
            for fragment in [b"12".as_slice(), b"345".as_slice(), b"\n".as_slice()] {
                pending_rx
                    .recv_timeout(remaining())
                    .expect("reader remains pending until the newline");
                assert_eq!(result_rx.try_recv(), Err(mpsc::TryRecvError::Empty));
                writer.write_all(fragment).unwrap();
                writer.flush().unwrap();
                resume_tx.send(()).unwrap();
            }
            assert_eq!(result_rx.recv_timeout(remaining()).unwrap(), Ok(12345));
        });
    }

    #[test]
    fn delayed_emacsclient_waits_off_worker_caller_and_keeps_expression() {
        let fixture = Fixture::new("delayed");
        let args = fixture.path("args");
        let started = fixture.path("started");
        let release = fixture.path("release");
        let script = fixture.script(
            "client",
            &format!(
                "printf '%s\\n' \"$@\" > {}\n: > {}\nwhile [ ! -e {} ]; do sleep 0.01; done",
                args.display(),
                started.display(),
                release.display()
            ),
        );
        let document = fixture.path("notes.org");
        let program = script.clone();
        let path = document.clone();
        let target = "file:target.org::Heading \"quoted\"\\tail\nnext".to_owned();
        let worker_target = target.clone();
        let job = WorkerJob::spawn("Link handoff", move |permit| {
            follow_link_with_program(permit, &path, &worker_target, program.as_os_str())
                .map_err(|error| error.to_string())
        });

        wait_for(&started);
        assert!(
            job.poll().is_none(),
            "the emacsclient wait is still pending"
        );
        fs::write(&release, []).unwrap();
        assert_eq!(job.wait_result(), Ok(()));

        let directory = fixture
            .0
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .into_owned()
            + "/";
        let expression = format!(
            "(progn (require 'org) (let ((default-directory {})) (org-link-open-from-string {})))",
            elisp_string(&directory),
            elisp_string(&format!("[[{target}]]"))
        );
        assert_eq!(
            fs::read_to_string(args).unwrap(),
            format!("-n\n--eval\n{expression}\n")
        );
    }

    #[test]
    fn emacsclient_failure_returns_the_sanitized_short_error() {
        let fixture = Fixture::new("failure");
        let script = fixture.script(
            "client",
            "printf 'server is busy\\nhint: retry later\\n' >&2\nexit 7",
        );
        let permit = WorkerPermit::for_test();
        let error = follow_link_with_program(
            &permit,
            &fixture.path("notes.org"),
            "file:target.org",
            script.as_os_str(),
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Other);
        assert_eq!(error.to_string(), "server is busy hint: retry later");
    }

    fn await_client_start(
        listener: &std::os::unix::net::UnixListener,
        job: &mut WorkerJob<()>,
        mut pending: impl FnMut(),
    ) -> libc::pid_t {
        use std::io::Read;
        loop {
            match listener.accept() {
                Ok((mut peer, _)) => {
                    let mut pid = String::new();
                    peer.read_to_string(&mut pid).unwrap();
                    let pid = pid.strip_suffix('\n').expect("complete client PID");
                    assert!(!pid.is_empty() && pid.bytes().all(|byte| byte.is_ascii_digit()));
                    let pid: libc::pid_t = pid.parse().unwrap();
                    assert!(pid > 0);
                    return pid;
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => panic!("client startup event: {error}"),
            }
            if let Some(result) = job.poll() {
                panic!("link worker finished before its startup event: {result:?}");
            }
            pending();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn dropping_link_worker_cancels_and_reaps_the_client() {
        const CASE: &str = "PERE_TEST_LINK_CANCELLATION_CLIENT";
        if let Some(socket) = std::env::var_os(CASE) {
            use std::io::Write;
            let socket = PathBuf::from(socket);
            let root = socket.parent().unwrap();
            fs::write(root.join("started"), []).unwrap();
            fs::write(root.join("pid"), format!("{}\n", std::process::id())).unwrap();
            let mut peer = std::os::unix::net::UnixStream::connect(socket).unwrap();
            writeln!(peer, "{}", std::process::id()).unwrap();
            drop(peer);
            // Same long-lived client as the original sleep fixture. The
            // cancellation must kill and reap it before this sleep ends.
            std::thread::sleep(Duration::from_secs(30));
            return;
        }
        let fixture = Fixture::new("cancel");
        let script = fixture.script(
            "client",
            r#"PERE_TEST_LINK_CANCELLATION_CLIENT="$0.socket" exec "$0.bin" --exact tui::external::tests::link_handoff::dropping_link_worker_cancels_and_reaps_the_client --nocapture"#,
        );
        std::os::unix::fs::symlink(std::env::current_exe().unwrap(), fixture.path("client.bin"))
            .unwrap();
        let listener =
            std::os::unix::net::UnixListener::bind(fixture.path("client.socket")).unwrap();
        listener.set_nonblocking(true).unwrap();
        let (result_tx, result_rx) = mpsc::channel();
        // The worker is deliberately not runnable until startup observation
        // is installed. Polling the old marker first deterministically fails.
        let (begin, started) = mpsc::sync_channel::<()>(0);
        let path = fixture.path("notes.org");
        let program = script.clone();
        let mut job = WorkerJob::spawn("Link handoff", move |permit| {
            started.recv().unwrap();
            let result =
                follow_link_with_program(permit, &path, "file:target.org", program.as_os_str());
            result_tx
                .send(result.as_ref().copied().map_err(io::Error::kind))
                .unwrap();
            result.map_err(|error| error.to_string())
        });
        let mut begin = Some(begin);
        // Wait for the actual client or a worker failure, rather than
        // charging scheduler delay against a five-second file poll.
        let pid = await_client_start(&listener, &mut job, || {
            if let Some(begin) = begin.take() {
                begin.send(()).unwrap();
            }
        });
        drop(job);
        assert_eq!(
            result_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            Err(io::ErrorKind::Interrupted)
        );
        // The worker publishes its result only after run_bounded has
        // killed and reaped the process group.
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
        assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
    }

    #[test]
    fn link_directory_requires_a_live_permit_and_uses_the_source_parent() {
        let fixture = Fixture::new("directory");
        let permit = WorkerPermit::for_test();
        assert_eq!(
            link_directory(&permit, &fixture.path("notes.org")).unwrap(),
            fixture.0.canonicalize().unwrap()
        );
        assert_eq!(elisp_string("a\"b\\c\n"), "\"a\\\"b\\\\c\\n\"");
    }
}

#[derive(Default)]
struct FakeTty {
    fail_enable: bool,
    fail_disable: bool,
    fail_prepare: bool,
    inline: bool,
    raw: bool,
    enables: usize,
    disables: usize,
    discards: usize,
    prepares: usize,
    restores: usize,
}

impl TerminalControl for FakeTty {
    fn enable_raw(&mut self) -> io::Result<()> {
        self.enables += 1;
        if self.fail_enable {
            return Err(io::Error::other("not a tty"));
        }
        self.raw = true;
        Ok(())
    }

    fn disable_raw(&mut self) -> io::Result<()> {
        self.disables += 1;
        if self.fail_disable {
            return Err(io::Error::other("tcsetattr failed"));
        }
        self.raw = false;
        Ok(())
    }

    fn discard_input(&mut self) {
        self.discards += 1;
    }

    fn prepare(&mut self, output: &mut impl Write) -> io::Result<bool> {
        self.prepares += 1;
        if self.fail_prepare {
            output.write_all(b"partial inline reservation")?;
            return Err(io::Error::other("region preparation failed"));
        }
        Ok(!self.inline)
    }

    fn restore(&mut self, output: &mut impl Write) -> io::Result<()> {
        self.restores += 1;
        if self.inline || self.fail_prepare {
            output.write_all(b"restored inline region")?;
        }
        Ok(())
    }
}

struct BrokenWriter {
    writes_left: usize,
}

impl Write for BrokenWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.writes_left == 0 {
            Err(io::Error::other("terminal write failed"))
        } else {
            self.writes_left -= 1;
            Ok(bytes.len())
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn leaving_touches_only_the_modes_that_were_entered() {
    let modes = TerminalModes::fixture();
    let mut output = Vec::new();
    // Raw mode fails, for example when stdin is not a terminal: nothing
    // was entered, so leaving writes nothing and restores nothing.
    let mut tty = FakeTty {
        fail_enable: true,
        ..FakeTty::default()
    };
    assert!(modes.enter(&mut output, &mut tty).is_err());
    modes.leave(&mut output, &mut tty).unwrap();
    assert!(output.is_empty());
    assert_eq!((tty.disables, tty.discards), (0, 0));

    let mut tty = FakeTty::default();
    modes.enter(&mut output, &mut tty).unwrap();
    let entered = String::from_utf8_lossy(&output).into_owned();
    assert!(entered.contains("\x1b[?1049h"));
    assert!(
        entered.contains("\x1b[?2004h"),
        "enter enables bracketed paste"
    );
    modes.enter(&mut output, &mut tty).unwrap();
    assert_eq!(output.len(), entered.len());
    assert_eq!(tty.enables, 1);

    output.clear();
    modes.leave(&mut output, &mut tty).unwrap();
    let left = String::from_utf8_lossy(&output).into_owned();
    assert!(left.contains("\x1b[?1049l"));
    assert!(
        left.contains("\x1b[?2004l"),
        "leave disables bracketed paste"
    );
    assert!(left.contains("\x1b[?7h"), "leaving restores autowrap");
    assert_eq!(left.matches("\x1b[<1u").count(), 1);
    assert!(!tty.raw);
    // Key releases reported under the popped flags are discarded.
    assert_eq!(tty.discards, 1);
    // A second leave (TerminalGuard after a suspend) must not pop the
    // kitty flags again.
    output.clear();
    modes.leave(&mut output, &mut tty).unwrap();
    assert!(output.is_empty());
    assert_eq!((tty.disables, tty.discards), (1, 1));
    assert_eq!((tty.prepares, tty.restores), (1, 1));

    // A suspend/resume or editor return uses the same paired transition.
    modes.enter(&mut output, &mut tty).unwrap();
    assert!(String::from_utf8_lossy(&output).contains("\x1b[?2004h"));
    output.clear();
    modes.leave(&mut output, &mut tty).unwrap();
    assert!(String::from_utf8_lossy(&output).contains("\x1b[?2004l"));
}

#[test]
fn worker_release_requires_one_successful_active_leave() {
    let modes = TerminalModes::fixture();
    let mut output = Vec::new();
    let mut tty = FakeTty::default();
    assert!(modes.leave(&mut output, &mut tty).unwrap().is_none());
    modes.enter(&mut output, &mut tty).unwrap();
    let release = modes.leave(&mut output, &mut tty).unwrap().unwrap();
    let (grant, reclaim) = crate::worker::ReleasedTerminal::new(release);
    assert!(!reclaim.restored().unwrap());
    assert!(modes.leave(&mut output, &mut tty).unwrap().is_none());
    drop(grant);
    assert!(reclaim.restored().unwrap());

    modes.enter(&mut output, &mut tty).unwrap();
    tty.fail_disable = true;
    assert!(modes.leave(&mut output, &mut tty).is_err());
    assert!(modes.leave(&mut output, &mut tty).unwrap().is_none());
}

#[test]
fn inline_modes_never_enter_or_leave_the_alternate_screen() {
    let modes = TerminalModes::fixture();
    let mut output = Vec::new();
    let mut tty = FakeTty {
        inline: true,
        ..FakeTty::default()
    };
    modes.enter(&mut output, &mut tty).unwrap();
    assert!(!String::from_utf8_lossy(&output).contains("\x1b[?1049h"));
    assert!(!modes.alternate.load(Ordering::Acquire));
    assert!(modes.features.load(Ordering::Acquire));
    output.clear();
    modes.leave(&mut output, &mut tty).unwrap();
    let left = String::from_utf8_lossy(&output);
    assert!(!left.contains("\x1b[?1049l"));
    assert!(left.contains("restored inline region"));
    assert_eq!((tty.prepares, tty.restores), (1, 1));
}

#[test]
fn failed_inline_preparation_is_restored_without_unmatched_mode_pops() {
    let modes = TerminalModes::fixture();
    let mut output = Vec::new();
    let mut tty = FakeTty {
        inline: true,
        fail_prepare: true,
        ..FakeTty::default()
    };
    assert_eq!(
        modes.enter(&mut output, &mut tty).unwrap_err().to_string(),
        "region preparation failed"
    );
    output.clear();
    modes.leave(&mut output, &mut tty).unwrap();
    assert_eq!(output, b"restored inline region");
    assert_eq!((tty.disables, tty.discards), (1, 0));
    assert_eq!((tty.prepares, tty.restores), (1, 1));
}

#[test]
fn a_partial_mode_write_is_cleaned_up_by_the_shared_leave_path() {
    let modes = TerminalModes::fixture();
    let mut tty = FakeTty::default();
    assert_eq!(
        modes
            .enter(&mut BrokenWriter { writes_left: 1 }, &mut tty)
            .unwrap_err()
            .to_string(),
        "terminal write failed"
    );
    assert!(modes.features.load(Ordering::Acquire));
    let mut cleanup = Vec::new();
    modes.leave(&mut cleanup, &mut tty).unwrap();
    assert!(String::from_utf8_lossy(&cleanup).contains("\x1b[?2004l"));
    assert!(!modes.features.load(Ordering::Acquire));
}

#[test]
fn a_failed_release_takes_the_terminal_back_without_running_the_body() {
    let modes = TerminalModes::fixture();
    let mut output = Vec::new();
    let mut tty = FakeTty::default();
    modes.enter(&mut output, &mut tty).unwrap();
    output.clear();
    tty.fail_disable = true;
    let mut ran = false;
    let result = modes.released(&mut output, &mut tty, || ran = true);
    assert_eq!(result.unwrap_err().to_string(), "tcsetattr failed");
    assert!(!ran);
    assert_eq!(tty.enables, 2);
    let written = String::from_utf8_lossy(&output).into_owned();
    assert!(written.find("\x1b[?1049l").unwrap() < written.find("\x1b[?1049h").unwrap());
    assert!(written.find("\x1b[?2004l").unwrap() < written.find("\x1b[?2004h").unwrap());
    assert!(modes.raw.load(Ordering::Acquire) && modes.features.load(Ordering::Acquire));

    tty.fail_disable = false;
    let released_start = output.len();
    let value = modes.released(&mut output, &mut tty, || 7);
    assert_eq!(value.unwrap(), 7);
    assert!(tty.raw);
    let transitions = String::from_utf8_lossy(&output[released_start..]);
    assert!(transitions.find("\x1b[?2004l").unwrap() < transitions.find("\x1b[?2004h").unwrap());
}

#[cfg(unix)]
#[test]
fn panic_drops_the_terminal_guard_and_restores_bracketed_paste() {
    const CHILD: &str = "PERE_TEST_PANIC_TERMINAL_GUARD";
    if std::env::var_os(CHILD).is_some() {
        let mut output = super::super::presenter::UiOutput::stdout();
        let guard = super::super::presenter::TerminalGuard::new(&output).unwrap();
        MODES.features.store(true, Ordering::Release);
        execute!(&mut output, Print("\x1b[?2004h")).unwrap();
        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = guard;
            panic!("exercise terminal guard during unwinding");
        }));
        assert!(panic.is_err());
        return;
    }

    use std::{
        fs::File,
        io::Read,
        os::{fd::FromRawFd, unix::process::CommandExt},
        process::Stdio,
    };

    let (mut master_fd, mut slave_fd) = (-1, -1);
    // SAFETY: openpty receives valid output pointers and optional null
    // pointers for the name, termios and window size.
    assert_eq!(
        unsafe {
            libc::openpty(
                &mut master_fd,
                &mut slave_fd,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
            )
        },
        0
    );
    // SAFETY: openpty returned two owned descriptors above.
    let mut master = unsafe { File::from_raw_fd(master_fd) };
    let slave = unsafe { File::from_raw_fd(slave_fd) };
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "tui::external::tests::panic_drops_the_terminal_guard_and_restores_bracketed_paste",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .env("TERM", "xterm-256color")
        .stdin(Stdio::from(slave.try_clone().unwrap()))
        .stdout(Stdio::from(slave.try_clone().unwrap()))
        .stderr(Stdio::from(slave));
    // SAFETY: pre_exec performs only session/TTY setup before exec, using
    // the child's already duplicated PTY descriptors.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            if libc::ioctl(0, libc::TIOCSCTTY as libc::c_ulong, 0) == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn().unwrap();
    drop(command);
    let status = child.wait().unwrap();

    let mut bytes = Vec::new();
    let mut chunk = [0; 4096];
    loop {
        match master.read(&mut chunk) {
            Ok(0) => break,
            Ok(count) => bytes.extend_from_slice(&chunk[..count]),
            Err(error) if error.raw_os_error() == Some(libc::EIO) => break,
            Err(error) => panic!("could not read terminal guard output: {error}"),
        }
    }
    assert!(
        status.success(),
        "terminal guard child failed: {status}\n{}",
        String::from_utf8_lossy(&bytes)
    );
    let enabled = bytes
        .windows(b"\x1b[?2004h".len())
        .position(|window| window == b"\x1b[?2004h")
        .expect("terminal setup enables bracketed paste");
    let disabled = bytes
        .windows(b"\x1b[?2004l".len())
        .position(|window| window == b"\x1b[?2004l")
        .expect("panic cleanup disables bracketed paste");
    assert!(enabled < disabled, "terminal cleanup follows setup");
}

/// The notice queue is process-wide; tests that read it take turns.
static NOTICE_QUEUE: Mutex<()> = Mutex::new(());

#[test]
fn spawned_openers_are_reaped() {
    let _queue = NOTICE_QUEUE.lock().unwrap_or_else(PoisonError::into_inner);
    let mut command = Command::new("sh");
    command.args(["-c", "exit 3"]);
    let mut owner = OpenerRequests::default();
    let id = owner.start("test target".into(), command);
    owner.pending[0].handoff.job.wait_ready();
    let result = owner.collect().pop().unwrap();
    assert_eq!(result.id, id);
    assert_eq!(result.target, "test target");
    assert_eq!(
        result.result,
        Err("Browser opener exited with status 3".into())
    );
    assert!(owner.collect().is_empty());
    owner.start("missing".into(), Command::new("/nonexistent/pere-opener"));
    owner.pending[0].handoff.job.wait_ready();
    assert!(owner.collect()[0].result.is_err());
    crate::worker::WorkerJob::<()>::fail_next_start_for_test();
    owner.start("unscheduled target".into(), Command::new("sh"));
    let failed = owner.collect().pop().unwrap();
    assert_eq!(failed.target, "unscheduled target");
    assert!(failed
        .result
        .unwrap_err()
        .contains("scripted start failure"));
    assert!(owner.collect().is_empty());
    assert_eq!(
        URL_OPENER,
        if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        }
    );
}
