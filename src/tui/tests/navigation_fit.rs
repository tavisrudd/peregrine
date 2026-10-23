//! Hidden-view geometry on return.

use crate::tui::App;
use std::path::Path;

#[test]
fn hidden_views_fit_the_screen_when_they_return() {
    use crate::tui::{fit_active_view, FileLink, ScreenSize, SourceView};
    let screen = ScreenSize {
        width: 100,
        height: 40,
    };
    // An Org view that missed resizes while a source view was on top.
    let mut app = App::new("* One\nBody\n", Path::new("fit.org"), 100, 30);
    let mut stage_rx = None;
    assert!(fit_active_view(screen, &mut app, None, &mut stage_rx));
    assert_eq!((app.width, app.height), (100, 40));
    // Height is no render input: the retained rows of this width serve it.
    assert!(stage_rx.is_none());
    assert!(!app.reflow_pending());
    assert!(!fit_active_view(screen, &mut app, None, &mut stage_rx));
    // A new width renders on a worker.
    let wider = ScreenSize {
        width: 120,
        height: 40,
    };
    assert!(fit_active_view(wider, &mut app, None, &mut stage_rx));
    assert!(stage_rx.is_some());

    // A source view laid out before the resize is refitted, and the Org
    // view behind it is left alone until it returns.
    let path = std::env::temp_dir()
        .join(format!("ov-fit-screen-{}", std::process::id()))
        .with_extension("rs");
    std::fs::write(&path, "fn main() {}\n").unwrap();
    let link = FileLink {
        path: path.clone(),
        revision: None,
        line: None,
        search: None,
        column: None,
    };
    let mut view = SourceView::open(&link, 100, 30).unwrap();
    let mut behind = App::new("* One\n", Path::new("behind.org"), 100, 30);
    let mut stage_rx = None;
    assert!(fit_active_view(
        screen,
        &mut behind,
        Some(&mut view),
        &mut stage_rx
    ));
    assert_eq!(view.panel_geometry().0, 100);
    assert_eq!(view.panel_geometry().1, 40);
    assert_eq!(behind.height, 30);
    assert!(stage_rx.is_none());
    std::fs::remove_file(path).unwrap();
}

/// Exercise the actual resize arm in an isolated process with a real terminal.
/// The child queues input so no timing assumption is needed to reach the arm.
#[cfg(unix)]
#[test]
fn startup_same_size_report_keeps_the_event_loop_projection() {
    use crate::tui::{bootstrap, interaction_input::InputEvent, presenter, run_core_loop};
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

    if !private_loop_terminal(
        "OV_TEST_SAME_SIZE_RESIZE_CHILD",
        "tui::tests::navigation_fit::startup_same_size_report_keeps_the_event_loop_projection",
    ) {
        return;
    }

    let path = Path::new("browser-demo/examples/welcome.org");
    let source = crate::document::OutlineDocument::from_source(
        &crate::mode::ORG_MODE,
        include_str!("../../../browser-demo/examples/welcome.org"),
        path,
    );
    let mut output = presenter::UiOutput::stdout();
    let guard = presenter::TerminalGuard::new(&output).unwrap();
    let mut initialized = bootstrap::initialize(
        &source,
        path,
        None,
        false,
        bootstrap::Startup::default(),
        &mut output,
    )
    .unwrap();
    let app = &initialized.runtime.navigation.app;
    assert_eq!((app.width, app.height), (124, 40));
    assert_eq!(app.rendered_width, 124);
    assert_eq!(app.frame_layout().rects.body.width, 124);
    let projection = app.view.clone();
    initialized.runtime.frame.input.deferred_event =
        Some(InputEvent::synthetic(Event::Resize(124, 40)));
    initialized
        .runtime
        .frame
        .input
        .typeahead
        .push_back(InputEvent::synthetic(Event::Key(KeyEvent::new(
            KeyCode::Char('-'),
            KeyModifiers::ALT,
        ))));
    run_core_loop(&source, None, &mut output, &mut initialized).unwrap();
    guard.finish().unwrap();
    assert!(
        initialized.runtime.navigation.stage_rx.is_none(),
        "same-size report started a render job"
    );
    assert!(
        std::sync::Arc::ptr_eq(&projection, &initialized.runtime.navigation.app.view),
        "same-size report replaced the startup projection"
    );
}

/// Keep a remaining terminal assertion or process failure isolated from the
/// test runner. The parent only examines sanitized screen text.
#[cfg(unix)]
fn private_loop_terminal(child_env: &str, test_name: &str) -> bool {
    if std::env::var_os(child_env).is_none() {
        use std::io::Read;
        use std::os::fd::{AsRawFd, FromRawFd};
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};

        let mut master = -1;
        let mut slave = -1;
        let size = libc::winsize {
            ws_row: 40,
            ws_col: 124,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: descriptor outputs and winsize point to valid storage;
        // null name/termios request the system defaults for this private PTY.
        assert_eq!(
            unsafe {
                libc::openpty(
                    &mut master,
                    &mut slave,
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    &size,
                )
            },
            0
        );
        // SAFETY: openpty returned fresh descriptors, each owned exactly once.
        let (mut master, slave) = unsafe {
            (
                std::fs::File::from_raw_fd(master),
                std::fs::File::from_raw_fd(slave),
            )
        };
        // SAFETY: fcntl only changes this fixture's master descriptor. Reads
        // must not block the deadline, and the child must not inherit it.
        unsafe {
            let flags = libc::fcntl(master.as_raw_fd(), libc::F_GETFL);
            assert!(flags >= 0);
            assert_eq!(
                libc::fcntl(master.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK),
                0
            );
            assert_eq!(
                libc::fcntl(master.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC),
                0
            );
        }
        struct Child(std::process::Child);
        impl Drop for Child {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", test_name, "--nocapture"])
            .env(child_env, "1")
            .env("XDG_CONFIG_HOME", "/dev/null/ov-test-config")
            .env("XDG_STATE_HOME", "/dev/null/ov-test-state")
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .stdin(Stdio::from(slave.try_clone().unwrap()))
            .stdout(Stdio::from(slave.try_clone().unwrap()))
            .stderr(Stdio::from(slave));
        let mut child = Child(command.spawn().unwrap());
        drop(command);
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut bytes = [0; 4096];
        let mut output = Vec::new();
        let status = loop {
            match master.read(&mut bytes) {
                Ok(length) => output.extend_from_slice(&bytes[..length]),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(error) if error.raw_os_error() == Some(libc::EIO) => {}
                other => panic!("fixture terminal read failed: {other:?}"),
            }
            if let Some(status) = child.0.try_wait().unwrap() {
                break status;
            }
            assert!(
                Instant::now() < deadline,
                "resize event-loop child did not finish"
            );
            std::thread::sleep(Duration::from_millis(2));
        };
        while let Ok(length) = master.read(&mut bytes) {
            if length == 0 {
                break;
            }
            output.extend_from_slice(&bytes[..length]);
        }
        let text = ov_text::strip_ansi(&String::from_utf8_lossy(&output));
        assert!(status.success(), "{text}");
        assert!(text.contains("1 passed"), "child test did not pass: {text}");
        return false;
    }

    // SAFETY: this branch runs only in the fresh child process. Its private
    // slave PTY becomes its controlling terminal; no user terminal is touched.
    unsafe {
        assert!(libc::setsid() > 0);
        assert_eq!(libc::ioctl(libc::STDIN_FILENO, libc::TIOCSCTTY, 0), 0);
    }

    true
}

#[cfg(unix)]
#[test]
fn warmed_left_right_event_loop_does_not_allocate() {
    use crate::tui::{bootstrap, presenter};
    use crossterm::event::KeyCode;
    if !private_loop_terminal(
        "OV_TEST_MOTION_LOOP_ALLOCATION_CHILD",
        "tui::tests::navigation_fit::warmed_left_right_event_loop_does_not_allocate",
    ) {
        return;
    }
    let text = "* Parent\nA short line for horizontal motion.\n";
    let fixture =
        crate::test_fixtures::FixtureDir::new(&[("loop-allocation.org", text.as_bytes())]);
    let path = fixture.path().join("loop-allocation.org");
    let source = crate::document::OutlineDocument::from_source(&crate::mode::ORG_MODE, text, &path);
    let mut output = presenter::UiOutput::stdout();
    let guard = presenter::TerminalGuard::new(&output).unwrap();
    let mut initialized = bootstrap::initialize(
        &source,
        &path,
        None,
        false,
        bootstrap::Startup::default(),
        &mut output,
    )
    .unwrap();
    assert_loop_motion_allocations(
        &source,
        &mut output,
        &mut initialized,
        &path,
        &[KeyCode::Right, KeyCode::Left],
        |nav| {
            (
                nav.app
                    .point
                    .as_ref()
                    .map_or(usize::MAX, |point| point.byte()),
                0,
            )
        },
    );
    guard.finish().unwrap();
}

#[cfg(unix)]
#[test]
fn warmed_source_horizontal_and_vertical_event_loop_does_not_allocate() {
    use crate::tui::{bootstrap, presenter, FileLink, SourceView};
    use crossterm::event::KeyCode;
    if !private_loop_terminal(
        "OV_TEST_SOURCE_LOOP_ALLOCATION_CHILD",
        "tui::tests::navigation_fit::warmed_source_horizontal_and_vertical_event_loop_does_not_allocate",
    ) { return; }
    let path = std::env::temp_dir().join(format!(
        "ov-source-loop-allocation-{}.rs",
        std::process::id()
    ));
    std::fs::write(&path, "fn outer() {\n    let first = 1;\n    fn child() {\n        let inner = 2;\n        let later = 3;\n    }\n    let last = 4;\n}\n").unwrap();
    struct Fixture<'a>(&'a Path);
    impl Drop for Fixture<'_> {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(self.0);
        }
    }
    let _fixture = Fixture(&path);
    let source = crate::document::OutlineDocument::from_source(&crate::mode::ORG_MODE, "", &path);
    let mut output = presenter::UiOutput::stdout();
    let guard = presenter::TerminalGuard::new(&output).unwrap();
    let mut initialized = bootstrap::initialize(
        &source,
        &path,
        None,
        false,
        bootstrap::Startup::default(),
        &mut output,
    )
    .unwrap();
    let mut view = SourceView::open(
        &FileLink {
            path: path.clone(),
            revision: None,
            line: Some(4),
            column: Some(9),
            search: None,
        },
        124,
        40,
    )
    .unwrap();
    view.wait_for_outline();
    view.wait_until("source loop fixture readiness", |view| {
        view.first_viewport_ready() && !view.waiting()
    });
    initialized.runtime.navigation.install_initial_source(view);
    assert_loop_motion_allocations(
        &source,
        &mut output,
        &mut initialized,
        &path,
        &[KeyCode::Right, KeyCode::Left, KeyCode::Down, KeyCode::Up],
        |nav| {
            let mark = nav.source_view.as_ref().expect("source owner").mark();
            (mark.line, mark.column)
        },
    );
    guard.finish().unwrap();
}

/// Exercise the actual loop with observed cursor-publication permits. Warm
/// every direction before counting, and prove every counted key moved point.
#[cfg(unix)]
fn assert_loop_motion_allocations(
    source: &crate::document::OutlineDocument,
    output: &mut crate::tui::presenter::UiOutput,
    initialized: &mut crate::tui::bootstrap::Initialized<'_>,
    path: &Path,
    keys: &[crossterm::event::KeyCode],
    point: impl Fn(&crate::tui::navigation::Navigation) -> (usize, usize),
) {
    use crate::tui::{interaction_input::InputEvent, interaction_statistics::Kind, run_core_loop};
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    // Keep monitoring active and prove the loaded file stays unchanged through
    // warm-up as well as counted passes.
    let watched = initialized
        .runtime
        .navigation
        .visible_file_resource()
        .expect("the motion fixture exercises a watched file");
    assert!(
        watched.file_stamp.is_some(),
        "motion fixture must have a loaded disk baseline: {path:?}",
    );
    for pass in 0..keys.len() * 3 {
        let code = keys[pass % keys.len()];
        // Fixture storage and ingress observation are outside the loop counter.
        initialized.root_path = path.to_owned();
        initialized.recent_files = vec![path.to_owned()];
        initialized.runtime.frame.input.deferred_event = Some(InputEvent::observed(
            Event::Key(KeyEvent::new(code, KeyModifiers::NONE)),
            Kind::Key,
            std::time::Instant::now(),
        ));
        initialized
            .runtime
            .frame
            .input
            .typeahead
            .push_back(InputEvent::synthetic(Event::Key(KeyEvent::new(
                KeyCode::Char('-'),
                KeyModifiers::ALT,
            ))));
        let before = point(&initialized.runtime.navigation);
        if pass < keys.len() * 2 {
            run_core_loop(source, None, output, initialized).unwrap();
        } else {
            let (result, allocations) = crate::alloc_count::count_allocations(|| {
                run_core_loop(source, None, output, initialized)
            });
            result.unwrap();
            assert_eq!(allocations, 0, "loop pass {code:?}");
            assert_ne!(
                point(&initialized.runtime.navigation),
                before,
                "queued {code:?} must actually move point"
            );
        }
        assert!(
            !watched.stale(),
            "unchanged motion fixture became stale on pass {pass} ({code:?}); path={path:?}; loaded stamp={:?}",
            watched.file_stamp,
        );
    }
}
