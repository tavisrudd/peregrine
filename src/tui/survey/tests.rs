use super::*;
use crate::document::mode::survey::tests::SURVEY;
pub(in crate::tui) use crate::document::mode::survey::tests::answered;
use crate::document::mode::survey::{Answer, question_at, tally};
use crate::org_scan::survey_facts;
use crate::test_fixtures::REGION_CARD;
use crate::tui::frame_state::{SessionRuntime, session_around};
use crate::tui::quit_wait::{self, QuitWait};
use crate::tui::{ViewCommand, visibility_dispatch, window::WindowPaint};

pub(in crate::tui) const THREE: &str =
    "#+pere_survey: t\n* Questions [0/3]\n- [ ] one\n- [ ] two\n- [ ] three\n";

/// Survey mode's handle.
pub(in crate::tui) fn survey_mode() -> Mode {
    Mode::of(&crate::document::mode::survey::SURVEY_MODE)
}

/// A buffer's modes with survey mode on.
pub(in crate::tui) fn survey_on() -> keymap::EnabledModes {
    let mut modes = keymap::EnabledModes::default();
    modes.insert(survey_mode());
    modes
}

/// The survey command `local` (`yes`, `next-unanswered`) of `registry`.
pub(in crate::tui) fn survey_command(
    registry: &keymap::registry::Registry,
    local: &str,
) -> Command {
    registry
        .lookup(&format!("core/survey-{local}"))
        .unwrap_or_else(|| panic!("core/survey-{local} is registered"))
}

/// Point's byte in the buffer's source.
fn point(app: &App) -> Option<usize> {
    app.editor_origin().map(|origin| origin.offset)
}

/// Move point to `byte` as an answer's landing does.
fn land(nav: &mut Navigation, byte: usize) {
    nav.selected_view_mut().command_move(byte, false);
}

/// The window's survey lighter, brought up to date.
fn lighter(nav: &mut Navigation) -> Option<String> {
    refresh_lighter(nav);
    nav.app.buffer_lighter.text.clone()
}

struct Fixture {
    runtime: SessionRuntime,
    path: PathBuf,
    directory: PathBuf,
    size: ScreenSize,
    pending: Option<PendingVisit>,
    /// The session's quit wait, over the writer alone.
    quit: QuitWait,
}
impl Fixture {
    /// A session `width` columns wide showing an Org file of `source`,
    /// point on its first question.
    fn new(name: &str, width: usize, source: &str) -> Self {
        let directory = std::env::temp_dir().join(format!(
            "pere-survey-async-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join("survey.org");
        std::fs::write(&path, source).unwrap();
        let resource = ResourceData::from_file(source.as_bytes().to_vec(), None, &path);
        let document =
            OutlineDocument::from_resource(&crate::document::mode::ORG_MODE, resource, &path)
                .unwrap();
        let app = App::from_document(&document, &path, width, 30);
        let mut nav = Navigation::new(app, None, false, path.clone());
        land(&mut nav, survey_facts(source).questions[0].start);
        let mut runtime = session_around(nav, directory.clone(), width, 40);
        let size = ScreenSize { width, height: 30 };
        runtime.frame.display.requested = size;
        Self {
            runtime,
            path,
            directory,
            size,
            pending: None,
            quit: QuitWait::default(),
        }
    }
    fn block_first(&mut self, failure: bool) -> std::sync::mpsc::Sender<()> {
        block_first(&mut self.runtime.navigation, failure)
    }
    /// Run survey command `local` (`yes`, `next-unanswered`) as a key does.
    fn run(&mut self, local: &str) {
        let command = survey_command(&self.runtime.registry, local);
        crate::tui::commands::registered(&mut self.runtime, command).unwrap();
    }
    /// Accept the open prompt with `text`, as the minibuffer does.
    fn accept(&mut self, text: &str) {
        let prompt = self.runtime.frame.input.overlay.take_text_prompt().unwrap();
        TextPrompt::close(&mut self.runtime.navigation);
        crate::tui::commands::effects::prompt_accepted(&mut self.runtime, prompt.purpose, text);
    }
    /// Settle the survey pipeline; true when a waiting quit exits.
    fn drive(&mut self) -> bool {
        let until = Instant::now() + Duration::from_secs(10);
        let mut quit = false;
        loop {
            quit |= self.poll(Instant::now()).1;
            if let Some(update) = self
                .runtime
                .navigation
                .poll_visit(&mut self.pending, self.size)
            {
                match update {
                    super::super::navigation::VisitUpdate::Reloaded { installed } => {
                        assert!(installed);
                        after_reload(&mut self.runtime.navigation);
                    }
                    super::super::navigation::VisitUpdate::Retrying { .. } => {}
                    _ => panic!("unexpected survey reload outcome"),
                }
            }
            let nav = &self.runtime.navigation;
            if (!busy(nav) && nav.survey.queued.is_empty()) || nav.survey.prompt_origin.is_some() {
                quit |= self.poll(Instant::now()).1;
                return quit;
            }
            assert!(Instant::now() < until, "survey pipeline did not settle");
            std::thread::yield_now();
        }
    }
    /// The writer's collection with its replay, then the quit wait's, as
    /// one session turn runs them: whether it redraws and whether a waiting
    /// quit exits.
    fn poll(&mut self, now: Instant) -> (bool, bool) {
        let redraw = self.collect();
        let quit = self.quit.deadline().is_some()
            && quit_step(&mut self.runtime.navigation, |nav| {
                self.quit.poll(&mut [&mut nav.survey], now)
            });
        (redraw, quit)
    }
    /// The writer's collection with its replay: whether it redraws.
    fn collect(&mut self) -> bool {
        let (mut redraw, replay) = poll(
            &mut self.runtime.navigation,
            &self.runtime.frame.input.overlay,
            self.size,
            &mut self.pending,
        );
        if let Some(command) = replay {
            replaying(&mut self.runtime.navigation, true);
            crate::tui::commands::registered(&mut self.runtime, command).unwrap();
            replaying(&mut self.runtime.navigation, false);
            redraw = true;
        }
        settle(&mut self.runtime.navigation, redraw)
    }
    fn request_quit(&mut self, now: Instant) -> bool {
        quit_step(&mut self.runtime.navigation, |nav| {
            self.quit.request(
                &mut [&mut nav.survey],
                now,
                crate::pick::Outcome::Cancelled,
                crate::tui::quit_wait::ExitIntent::Quit,
            )
        })
    }
    fn external_quit(&mut self, now: Instant) -> bool {
        quit_step(&mut self.runtime.navigation, |nav| {
            self.quit.external(&mut [&mut nav.survey], now)
        })
    }
    fn text(&self) -> String {
        std::fs::read_to_string(&self.path).unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.directory).unwrap();
    }
}
/// Answer the first question of [`THREE`] yes through a writer that waits
/// for the returned sender (and fails when `failure`).
pub(in crate::tui) fn block_first(
    nav: &mut Navigation,
    failure: bool,
) -> std::sync::mpsc::Sender<()> {
    let (release, wait) = std::sync::mpsc::channel();
    let (entered, entering) = std::sync::mpsc::channel();
    let edit = crate::document::mode::survey::edit(&survey_facts(THREE), 0, Some(&Answer::Yes));
    save_with(
        nav,
        Some(survey_mode()),
        edit,
        move |permit, path, expected, text| {
            entered.send(std::thread::current().id()).unwrap();
            wait.recv()
                .map_err(|_| "test writer abandoned".to_owned())?;
            if failure {
                Err("injected write failure".to_owned())
            } else {
                write_guarded(permit, path, expected, text)
            }
        },
    );
    let worker = entering.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_ne!(worker, std::thread::current().id());
    release
}

/// One quit-wait step, echoing its notice as the session does; true when
/// it exits.
fn quit_step(nav: &mut Navigation, step: impl FnOnce(&mut Navigation) -> quit_wait::Step) -> bool {
    let quit_wait::Step { exit, notice } = step(nav);
    if let Some(notice) = notice {
        nav.echo(notice);
    }
    exit.is_some()
}

#[test]
fn delayed_save_fifo_and_quit_drain_publish_each_answer_before_replay() {
    for width in [100, 54] {
        let mut fixture = Fixture::new("fifo", width, THREE);
        let release = fixture.block_first(false);
        fixture.run("no");
        fixture.run("yes");
        assert_eq!(fixture.text(), THREE, "the worker is still held");
        assert_eq!(
            fixture
                .runtime
                .navigation
                .app
                .buffer
                .resource()
                .text()
                .unwrap(),
            THREE
        );
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..32 {
                assert_eq!(fixture.poll(Instant::now()), (false, false));
            }
        });
        assert_eq!(allocations, 0);
        fixture.runtime.navigation.app.reflow(width, 28);
        assert!(!fixture.request_quit(Instant::now()));
        assert!(
            fixture
                .runtime
                .navigation
                .app
                .echo_message
                .as_deref()
                .unwrap()
                .contains("Saving survey answers")
        );
        release.send(()).unwrap();
        assert!(fixture.drive());
        let expected = answered(THREE, 0, Some(Answer::Yes));
        let expected = answered(&expected, 1, Some(Answer::No));
        let expected = answered(&expected, 2, Some(Answer::Yes));
        assert_eq!(fixture.text(), expected);
        assert_eq!(
            fixture
                .runtime
                .navigation
                .app
                .buffer
                .resource()
                .text()
                .unwrap(),
            expected
        );
        let facts = survey_facts(&expected);
        assert_eq!(tally(&facts), (3, 3));
        assert!(expected.contains("[3/3]"));
        assert_eq!(
            question_at(
                &expected,
                &facts,
                point(&fixture.runtime.navigation.app).unwrap()
            ),
            Some(2)
        );
        assert!(fixture.runtime.navigation.survey.writing.is_none());
        assert_eq!(
            lighter(&mut fixture.runtime.navigation).as_deref(),
            Some("Survey 3/3")
        );
        fixture.poll(Instant::now());
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..32 {
                assert!(!super::pending(&fixture.runtime.navigation));
                assert_eq!(fixture.poll(Instant::now()), (false, false));
            }
        });
        assert_eq!(allocations, 0);
    }
}

#[test]
fn quit_timeout_keeps_the_write_and_viewer_alive_then_collects_the_commit() {
    let mut fixture = Fixture::new("timeout", 100, THREE);
    let release = fixture.block_first(false);
    let now = Instant::now();
    assert!(!fixture.request_quit(now));
    assert!(!fixture.poll(now + Duration::from_secs(2)).1);
    assert!(fixture.runtime.navigation.survey.writing.is_some());
    assert!(
        fixture
            .runtime
            .navigation
            .app
            .echo_message
            .as_deref()
            .unwrap()
            .contains("timed out")
    );
    assert_eq!(fixture.text(), THREE);
    release.send(()).unwrap();
    assert!(!fixture.drive());
    assert_eq!(fixture.text(), answered(THREE, 0, Some(Answer::Yes)));
    assert!(
        fixture
            .runtime
            .navigation
            .app
            .echo_message
            .as_deref()
            .unwrap()
            .contains("timed out")
    );
    assert!(!fixture.external_quit(Instant::now()));
    assert!(fixture.request_quit(Instant::now()));
}

/// A survey save that lands and is collected before the deadline lets a
/// quit polled at exactly the deadline exit, without failing the wait.
#[test]
fn a_save_collected_by_the_deadline_exits_at_the_deadline() {
    let mut fixture = Fixture::new("deadline-edge", 100, THREE);
    let release = fixture.block_first(false);
    let now = Instant::now();
    assert!(!fixture.request_quit(now));
    let due = fixture.quit.deadline().unwrap();
    assert_eq!(due, now + quit_wait::BOUND);
    release.send(()).unwrap();
    // Collect the write and its reload with the quit's clock held before
    // the deadline.
    let until = Instant::now() + Duration::from_secs(10);
    while busy(&fixture.runtime.navigation) {
        fixture.collect();
        if let Some(super::super::navigation::VisitUpdate::Reloaded { installed }) = fixture
            .runtime
            .navigation
            .poll_visit(&mut fixture.pending, fixture.size)
        {
            assert!(installed);
            after_reload(&mut fixture.runtime.navigation);
        }
        assert!(Instant::now() < until, "survey pipeline did not settle");
        std::thread::yield_now();
    }
    assert!(fixture.quit.deadline().is_some(), "the quit still waits");
    assert_eq!(fixture.poll(due), (false, true));
    assert!(!fixture.quit.failed());
    assert_eq!(fixture.text(), answered(THREE, 0, Some(Answer::Yes)));
}

#[test]
fn failed_write_counts_discarded_answers_and_does_not_move_point_or_exit() {
    let mut fixture = Fixture::new("failure", 100, THREE);
    let release = fixture.block_first(true);
    for command in ["no", "next-unanswered", "other"] {
        fixture.run(command);
    }
    let next = survey_facts(THREE).questions[1].start;
    land(&mut fixture.runtime.navigation, next);
    let before = point(&fixture.runtime.navigation.app);
    assert!(!fixture.request_quit(Instant::now()));
    assert!(
        !file_change_is_news(&fixture.runtime.navigation),
        "the write in flight is ours"
    );
    release.send(()).unwrap();
    assert!(!fixture.drive());
    assert!(
        !file_change_is_news(&fixture.runtime.navigation),
        "the failure notice stays"
    );
    input_started(&mut fixture.runtime.navigation);
    assert!(file_change_is_news(&fixture.runtime.navigation));
    assert_eq!(fixture.text(), THREE);
    assert_eq!(point(&fixture.runtime.navigation.app), before);
    let message = fixture
        .runtime
        .navigation
        .app
        .echo_message
        .as_deref()
        .unwrap();
    assert!(message.contains("write failed"), "{message}");
    assert!(message.contains("2 answers discarded"), "{message}");
    assert!(fixture.runtime.navigation.survey.queued.is_empty());
    assert!(fixture.quit.deadline().is_none());
    let detail = take_diagnostic(&mut fixture.runtime.navigation).unwrap();
    assert!(detail.contains("2 answers discarded (3 commands)"));
    assert!(detail.contains("injected write failure"));
}

#[test]
fn full_queue_refuses_overflow_and_reports_every_discarded_answer() {
    let mut fixture = Fixture::new("overflow", 100, THREE);
    let release = fixture.block_first(true);
    for _ in 0..MAX_QUEUED + 1 {
        fixture.run("yes");
    }
    assert_eq!(fixture.runtime.navigation.survey.queued.len(), MAX_QUEUED);
    assert!(
        fixture
            .runtime
            .navigation
            .app
            .echo_message
            .as_deref()
            .unwrap()
            .contains("queue full")
    );
    release.send(()).unwrap();
    fixture.drive();
    assert!(
        fixture
            .runtime
            .navigation
            .app
            .echo_message
            .as_deref()
            .unwrap()
            .contains("32 answers discarded")
    );
    assert_eq!(fixture.text(), THREE);
}

#[test]
fn navigation_and_mode_changes_never_retarget_an_admitted_write() {
    for change in [0, 1, 2] {
        let mut fixture = Fixture::new("origin", 100, THREE);
        let release = fixture.block_first(false);
        fixture.run("no");
        if change == 1 {
            assert_eq!(
                fixture.runtime.navigation.toggle_buffer_mode(survey_mode()),
                Some(false)
            );
        } else if change == 2 {
            fixture.runtime.navigation.displayed_identity =
                Some(super::super::buffer_store::ProviderIdentity::provisional(
                    fixture.runtime.navigation.key().into(),
                ));
        } else {
            fixture.runtime.navigation.app =
                App::new("* Another buffer\n", Path::new("another.org"), 100, 30);
        }
        let resource = fixture.runtime.navigation.app.buffer.resource().clone();
        release.send(()).unwrap();
        fixture.drive();
        assert_eq!(fixture.text(), answered(THREE, 0, Some(Answer::Yes)));
        assert!(Arc::ptr_eq(
            &resource,
            fixture.runtime.navigation.app.buffer.resource()
        ));
        assert!(fixture.runtime.navigation.survey.queued.is_empty());
    }
}

#[test]
fn queued_navigation_and_other_prompt_preserve_fifo_and_prompt_identity() {
    let mut fixture = Fixture::new("other", 100, THREE);
    let release = fixture.block_first(false);
    for command in ["next-unanswered", "previous-unanswered", "no", "other"] {
        fixture.run(command);
    }
    release.send(()).unwrap();
    fixture.drive();
    assert!(matches!(
        fixture.runtime.frame.input.overlay,
        Overlay::TextPrompt(_)
    ));
    assert_eq!(tally(&survey_facts(&fixture.text())), (2, 3));
    fixture.accept("maybe");
    fixture.drive();
    assert!(fixture.text().contains("three → other: maybe"));
    fixture.run("other");
    assert!(matches!(
        fixture.runtime.frame.input.overlay,
        Overlay::TextPrompt(_)
    ));
    fixture.runtime.navigation.app =
        App::new("* Replacement\n", Path::new("replacement.org"), 100, 30);
    fixture.accept("wrong");
    assert!(fixture.runtime.navigation.survey.writing.is_none());
    assert!(!fixture.text().contains("wrong"));
}

#[test]
fn changed_disk_refuses_the_write_marks_stale_and_reports_zero_discards() {
    let mut fixture = Fixture::new("conflict", 100, THREE);
    let release = fixture.block_first(false);
    std::fs::write(&fixture.path, "external edit").unwrap();
    release.send(()).unwrap();
    fixture.drive();
    assert_eq!(fixture.text(), "external edit");
    assert_eq!(
        fixture
            .runtime
            .navigation
            .app
            .buffer
            .resource()
            .text()
            .unwrap(),
        THREE
    );
    assert!(fixture.runtime.navigation.app.buffer.resource().stale());
    let message = fixture
        .runtime
        .navigation
        .app
        .echo_message
        .as_deref()
        .unwrap();
    assert!(
        message.starts_with("Survey write failed; 0 answers discarded"),
        "{message}"
    );
}

#[test]
fn committed_save_reload_failure_is_not_a_failed_or_repeated_write() {
    let mut fixture = Fixture::new("reload-failure", 100, THREE);
    let release = fixture.block_first(false);
    fixture.run("no");
    assert!(!fixture.request_quit(Instant::now()));
    release.send(()).unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    while fixture.runtime.navigation.survey.landing.is_none() {
        assert!(!fixture.poll(Instant::now()).1);
        assert!(Instant::now() < until);
        std::thread::yield_now();
    }
    reload_failed(&mut fixture.runtime.navigation, "injected reload failure");
    fixture.pending = None;
    assert!(!fixture.poll(Instant::now()).1);
    assert_eq!(fixture.text(), answered(THREE, 0, Some(Answer::Yes)));
    assert_eq!(
        fixture
            .runtime
            .navigation
            .app
            .buffer
            .resource()
            .text()
            .unwrap(),
        THREE
    );
    assert!(fixture.runtime.navigation.survey.queued.is_empty());
    assert!(fixture.quit.deadline().is_none());
    let message = fixture
        .runtime
        .navigation
        .app
        .echo_message
        .as_deref()
        .unwrap();
    assert!(
        message.starts_with("Saved; reload failed; 1 answer discarded"),
        "{message}"
    );
    assert!(!message.contains("write failed"));
}

#[test]
fn cancelling_other_resumes_queued_answers_and_clear_uses_the_same_worker() {
    let mut fixture = Fixture::new("cancel-other", 100, THREE);
    let release = fixture.block_first(false);
    for command in ["other", "yes"] {
        fixture.run(command);
    }
    release.send(()).unwrap();
    fixture.drive();
    let prompt = fixture
        .runtime
        .frame
        .input
        .overlay
        .take_text_prompt()
        .unwrap();
    prompt_cancelled(&mut fixture.runtime.navigation, prompt.purpose);
    TextPrompt::close(&mut fixture.runtime.navigation);
    fixture.drive();
    let expected = answered(THREE, 0, Some(Answer::Yes));
    let expected = answered(&expected, 1, Some(Answer::Yes));
    assert_eq!(fixture.text(), expected);
    let first = survey_facts(&expected).questions[0].start;
    land(&mut fixture.runtime.navigation, first);
    fixture.run("clear");
    fixture.drive();
    assert_eq!(fixture.text(), answered(&expected, 0, None));
}

#[test]
fn guarded_worker_failures_preserve_bytes_and_only_remove_owned_temporaries() {
    let fixture = Fixture::new("faults", 100, THREE);
    let permit = WorkerPermit::for_test();
    let text = answered(THREE, 0, Some(Answer::Yes));
    for failed in [
        WriteStep::Create,
        WriteStep::Write,
        WriteStep::Sync,
        WriteStep::Replace,
    ] {
        let result = write_guarded_with(&permit, &fixture.path, THREE.as_bytes(), &text, |step| {
            if step == failed {
                Err(io::Error::other("injected I/O failure"))
            } else {
                Ok(())
            }
        });
        assert!(result.is_err());
        assert_eq!(fixture.text(), THREE);
        assert_eq!(std::fs::read_dir(&fixture.directory).unwrap().count(), 1);
    }
    let temporary = fixture
        .directory
        .join(format!(".survey.org.pere-survey-{}", std::process::id()));
    std::fs::write(&temporary, "foreign temporary").unwrap();
    assert!(write_guarded(&permit, &fixture.path, THREE.as_bytes(), &text).is_err());
    assert_eq!(
        std::fs::read_to_string(&temporary).unwrap(),
        "foreign temporary"
    );
    std::fs::remove_file(temporary).unwrap();
    let result = write_guarded_with(&permit, &fixture.path, THREE.as_bytes(), &text, |step| {
        if step == WriteStep::Replace {
            std::fs::write(&fixture.path, "external edit")?;
        }
        Ok(())
    });
    assert!(result.unwrap_err().contains("changed on disk"));
    assert_eq!(fixture.text(), "external edit");
    assert_eq!(std::fs::read_dir(&fixture.directory).unwrap().count(), 1);
}

#[test]
fn command_support_uses_whole_host_proof_and_preserves_read_only_navigation() {
    use crate::document::mode::ORG_MODE;
    use crate::mode::LOG_MODE;
    use crate::resource::{OriginDescriptor, SnapshotAuthority};
    struct Controller;
    impl SnapshotAuthority for Controller {
        fn path(&self) -> &Path {
            Path::new("controller.org")
        }
        fn matches(&self, _: &Path, _: Option<&str>) -> bool {
            true
        }
        fn current(&self) -> Option<bool> {
            Some(true)
        }
        fn read(&self, _: &crate::worker::WorkerPermit, _: bool) -> io::Result<Arc<ResourceData>> {
            panic!("support query must not read a controller")
        }
    }
    let mut opaque = ResourceData::from_backend(SURVEY.as_bytes().to_vec(), None, "version".into());
    Arc::get_mut(&mut opaque).unwrap().authority = Some(Arc::new(Controller));
    assert!(opaque.can_reload());
    assert!(!opaque.has_physical_origin());
    assert!(!super::super::external::editor_source_supported(
        Path::new("opaque:"),
        &opaque
    ));
    assert!(
        super::super::store_link::source_supported(&ORG_MODE, Path::new("opaque:"), &opaque)
            .is_err()
    );
    assert!(!super::super::file_info::FileInfo::supported(&opaque));
    for (revision, controller, writable) in [
        (false, false, true),
        (true, false, false),
        (false, true, false),
    ] {
        let path = Path::new("survey.org");
        let mut resource = ResourceData::from_file(
            SURVEY.as_bytes().to_vec(),
            revision.then(|| "commit".to_owned()),
            path,
        );
        if controller {
            let data = Arc::get_mut(&mut resource).unwrap();
            data.authority = Some(Arc::new(Controller));
            data.origin = Some(Arc::new(OriginDescriptor {
                path: path.to_owned(),
                cwd: Path::new(".").to_owned(),
                repository: None,
                link_repository: None,
            }));
        }
        let document = OutlineDocument::from_resource(&ORG_MODE, resource.clone(), path).unwrap();
        let (support, allocations) = crate::alloc_count::count_allocations(|| {
            Support::for_document(&ORG_MODE, &document, &resource)
        });
        assert!(support.whole_file);
        assert_eq!(support.file_edit, writable);
        assert_eq!(allocations, 0);
        let navigation = Navigation::new(
            App::from_document(&document, path, 100, 30),
            None,
            false,
            path.to_owned(),
        );
        let live = super::support(&navigation);
        assert!(live.whole_file);
        assert_eq!(live.file_edit, writable);
        assert_eq!(resource.can_reload(), !revision || controller);
        assert_eq!(
            super::super::file_info::FileInfo::supported(&resource),
            !controller
        );
        assert!(super::super::buffer::StorePoint::link_supported(
            &navigation.app
        ));
        assert!(super::super::buffer::StorePoint::editor_supported(
            &navigation.app
        ));
        assert!(!Support::for_document(&LOG_MODE, &document, &resource).whole_file);
        let expanded = OutlineDocument::from_prepared(
            &ORG_MODE,
            resource.clone(),
            "* Included question\n- [ ] Answer\n".to_owned().into(),
            Default::default(),
        );
        assert!(!Support::for_document(&ORG_MODE, &expanded, &resource).whole_file);
        let unmapped = Navigation::new(
            App::from_document(&expanded, path, 100, 30),
            None,
            false,
            path.to_owned(),
        );
        assert!(!super::super::buffer::StorePoint::link_supported(
            &unmapped.app
        ));
        assert!(!super::super::buffer::StorePoint::editor_supported(
            &unmapped.app
        ));
        assert!(!Support::for_document(&ORG_MODE, &document.section(0..4), &resource).whole_file);
    }
}

#[test]
fn writes_are_refused_when_the_file_changed() {
    let directory = std::env::temp_dir().join(format!(
        "pere-survey-test-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("survey.org");
    std::fs::write(&path, SURVEY).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
    }
    let text = answered(SURVEY, 0, Some(Answer::Yes));
    assert_eq!(
        write_guarded(&WorkerPermit::for_test(), &path, b"older text", &text),
        Err("File changed on disk; C-l reloads it before answering".to_owned())
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), SURVEY);
    write_guarded(&WorkerPermit::for_test(), &path, SURVEY.as_bytes(), &text).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o640);
    }
    let entries: Vec<_> = std::fs::read_dir(&directory).unwrap().collect();
    assert_eq!(entries.len(), 1, "no temporary file is left behind");
    std::fs::remove_file(&path).unwrap();
    std::fs::remove_dir(&directory).unwrap();
}

/// The file and point line after each step of
/// [`answers_write_the_bytes_recorded_before_the_effect_contract`], recorded
/// on `439dca60f`.
const RECORDED: &[(&str, usize)] = &[
    (
        concat!(
            "#+pere_survey: t\n",
            "* Closes [1/3]\n",
            "- [X] C123: close as delivered? [[file:../C123/index.org][card]] → yes\n",
            "- [ ] C108: close?\n",
            "  second line of C108 [[file:x.org][x]]\n",
            "  - [ ] nested sub-question\n",
            "* Parks [50%]\n",
            "- [X] C59: park? → other: keep only code-block styles\n",
            "- [ ] C60: park?\n",
        ),
        4,
    ),
    (
        concat!(
            "#+pere_survey: t\n",
            "* Closes [2/3]\n",
            "- [X] C123: close as delivered? [[file:../C123/index.org][card]] → yes\n",
            "- [ ] C108: close?\n",
            "  second line of C108 [[file:x.org][x]]\n",
            "  - [X] nested sub-question → no\n",
            "* Parks [50%]\n",
            "- [X] C59: park? → other: keep only code-block styles\n",
            "- [ ] C60: park?\n",
        ),
        9,
    ),
    (
        concat!(
            "#+pere_survey: t\n",
            "* Closes [2/3]\n",
            "- [X] C123: close as delivered? [[file:../C123/index.org][card]] → yes\n",
            "- [ ] C108: close?\n",
            "  second line of C108 [[file:x.org][x]]\n",
            "  - [X] nested sub-question → no\n",
            "* Parks [50%]\n",
            "- [X] C59: park? → other: keep only code-block styles\n",
            "- [ ] C60: park?\n",
        ),
        4,
    ),
    (
        concat!(
            "#+pere_survey: t\n",
            "* Closes [2/3]\n",
            "- [X] C123: close as delivered? [[file:../C123/index.org][card]] → yes\n",
            "- [ ] C108: close?\n",
            "  second line of C108 [[file:x.org][x]]\n",
            "  - [X] nested sub-question → no\n",
            "* Parks [50%]\n",
            "- [X] C59: park? → other: keep all   styles\n",
            "- [ ] C60: park?\n",
        ),
        9,
    ),
    (
        concat!(
            "#+pere_survey: t\n",
            "* Closes [1/3]\n",
            "- [ ] C123: close as delivered? [[file:../C123/index.org][card]]\n",
            "- [ ] C108: close?\n",
            "  second line of C108 [[file:x.org][x]]\n",
            "  - [X] nested sub-question → no\n",
            "* Parks [50%]\n",
            "- [X] C59: park? → other: keep all   styles\n",
            "- [ ] C60: park?\n",
        ),
        3,
    ),
    (
        concat!(
            "#+pere_survey: t\n",
            "* Closes [1/3]\n",
            "- [ ] C123: close as delivered? [[file:../C123/index.org][card]]\n",
            "- [ ] C108: close?\n",
            "  second line of C108 [[file:x.org][x]]\n",
            "  - [X] nested sub-question → no\n",
            "* Parks [100%]\n",
            "- [X] C59: park? → other: keep all   styles\n",
            "- [X] C60: park? → yes\n",
        ),
        3,
    ),
    (
        concat!(
            "#+pere_survey: t\n",
            "* Closes [2/3]\n",
            "- [ ] C123: close as delivered? [[file:../C123/index.org][card]]\n",
            "- [X] C108: close?\n",
            "  second line of C108 [[file:x.org][x]] → other: later\n",
            "  - [X] nested sub-question → no\n",
            "* Parks [100%]\n",
            "- [X] C59: park? → other: keep all   styles\n",
            "- [X] C60: park? → yes\n",
        ),
        3,
    ),
    (
        concat!(
            "#+pere_survey: t\n",
            "* Closes [2/3]\n",
            "- [ ] C123: close as delivered? [[file:../C123/index.org][card]]\n",
            "- [X] C108: close?\n",
            "  second line of C108 [[file:x.org][x]] → other: later\n",
            "  - [X] nested sub-question → no\n",
            "* Parks [100%]\n",
            "- [X] C59: park? → other: keep all   styles\n",
            "- [X] C60: park? → yes\n",
        ),
        3,
    ),
    (
        concat!(
            "#+pere_survey: t\n",
            "* Closes [2/3]\n",
            "- [ ] C123: close as delivered? [[file:../C123/index.org][card]]\n",
            "- [X] C108: close?\n",
            "  second line of C108 [[file:x.org][x]] → other: later\n",
            "  - [X] nested sub-question → no\n",
            "* Parks [100%]\n",
            "- [X] C59: park? → other: keep all   styles\n",
            "- [X] C60: park? → yes\n",
        ),
        3,
    ),
];

fn overview_navigation_answers_the_revealed_question(
    command: &str,
    initial: usize,
    expected: &str,
) {
    let source = "#+pere_survey: t\n* First [0/1]\n- [ ] one\n* Second [0/1]\n- [ ] two\n* End\n";
    let mut fixture = Fixture::new(command, 100, source);
    land(&mut fixture.runtime.navigation, initial);
    let reconcile = |fixture: &mut Fixture| {
        let nav = &mut fixture.runtime.navigation;
        let layout = nav.app.frame_layout();
        let selected = nav.selected_id;
        WindowPaint::reconcile_cursor(&mut nav.app, layout, selected);
    };
    reconcile(&mut fixture);
    visibility_dispatch::run_org_cycle(&mut fixture.runtime.navigation, ViewCommand::OrgShifttab);
    reconcile(&mut fixture);
    fixture.run(command);
    reconcile(&mut fixture);
    fixture.run("yes");
    fixture.drive();
    assert!(fixture.text().contains(expected), "{}", fixture.text());
}

#[test]
fn overview_next_answers_the_revealed_question() {
    overview_navigation_answers_the_revealed_question("next-unanswered", 0, "- [X] one → yes");
}

#[test]
fn overview_previous_answers_the_revealed_question() {
    let source = "#+pere_survey: t\n* First [0/1]\n- [ ] one\n* Second [0/1]\n- [ ] two\n* End\n";
    overview_navigation_answers_the_revealed_question(
        "previous-unanswered",
        source.find("* End").unwrap(),
        "- [X] two → yes",
    );
}

/// Survey answers through the command path and the worker write the bytes
/// recorded before the answers moved onto the effect contract (C1262): a
/// fraction and a percent cookie, a multi-line and a nested question, and an
/// earlier other answer that a new one replaces. Point lands on the same
/// line after each answer and each move to an unanswered question.
#[test]
fn answers_write_the_bytes_recorded_before_the_effect_contract() {
    let mut fixture = Fixture::new("bytes", 100, SURVEY);
    let mut written = Vec::new();
    for (question, local, other) in [
        (0, "yes", None),
        (2, "no", None),
        (0, "next-unanswered", None),
        (3, "other", Some("keep all\n  styles ")),
        (0, "clear", None),
        (4, "yes", None),
        (1, "other", Some("later")),
        (0, "next-unanswered", None),
        (4, "previous-unanswered", None),
    ] {
        let text = fixture.text();
        land(
            &mut fixture.runtime.navigation,
            survey_facts(&text).questions[question].start,
        );
        fixture.run(local);
        if let Some(answer) = other {
            fixture.accept(answer);
        }
        fixture.drive();
        let text = fixture.text();
        let point = point(&fixture.runtime.navigation.app).unwrap();
        let line = text[..point].matches('\n').count() + 1;
        written.push((text, line));
    }
    let recorded: Vec<_> = RECORDED
        .iter()
        .map(|(text, line)| (text.to_string(), *line))
        .collect();
    assert_eq!(written, recorded);
}

/// Quit while the survey save in flight is held, then let the wait expire:
/// the viewer stays open, and a repeated controller shutdown cannot rearm it.
pub(in crate::tui) fn expire_pending_quit(runtime: &mut crate::tui::frame_state::SessionRuntime) {
    use crate::tui::frame_state::{QuitDecision, Turn};
    let now = Instant::now();
    assert!(matches!(
        runtime.request_user_quit(ExitIntent::Quit, now),
        Turn::Redraw
    ));
    let deadline = runtime.quit_wait.deadline();
    for _ in 0..2 {
        assert!(matches!(
            runtime.request_external_quit(now),
            QuitDecision::FallThrough
        ));
    }
    assert_eq!(runtime.quit_wait.deadline(), deadline);
    let mut pending = None;
    runtime.poll_survey(&mut pending);
    assert!(runtime.poll_quit_wait(now + quit_wait::BOUND).is_none());
    assert!(runtime.quit_wait.failed());
    assert!(runtime.quit_wait.deadline().is_none());
    assert!(matches!(
        runtime.request_external_quit(now + quit_wait::BOUND),
        QuitDecision::FallThrough
    ));
    assert!(runtime.quit_wait.deadline().is_none());
}

/// Survey navigation's whole dispatch through the effect contract (the
/// registered command path: availability, the writer's admission, the
/// native body with its question scan, and the applier's checked
/// `MovePoint`) against the direct dispatch it replaced (the whole-file
/// check, the same scan and [`land`]), on the UI thread. Run pinned:
/// `taskset -c CORE target/.../peregrine-* --ignored --exact
/// tui::survey::tests::navigation_contract_cost --nocapture`.
#[test]
#[ignore = "instruction measurement; run pinned by hand"]
fn navigation_contract_cost() {
    use crate::directory::profile_harness::sample;
    use crate::document::mode::survey::unanswered_from;
    const DISPATCHES: usize = 200;
    const ROUNDS: usize = 9;
    for questions in [5, 200] {
        let mut source = format!("#+pere_survey: t\n* Questions [0/{questions}]\n");
        for index in 0..questions {
            source.push_str(&format!("- [ ] question {index}\n"));
        }
        let path = std::env::temp_dir().join(format!("pere-c1262-{questions}.org"));
        let resource = ResourceData::from_file(source.clone().into_bytes(), None, &path);
        let document =
            OutlineDocument::from_resource(&crate::document::mode::ORG_MODE, resource, &path)
                .unwrap();
        let app = App::from_document(&document, &path, 100, 30);
        let nav = Navigation::new(app, None, false, path.clone());
        let mut runtime = session_around(nav, std::env::temp_dir(), 100, 40);
        let facts = survey_facts(&source);
        let middle = facts.questions[questions / 2 - 1].start;
        land(&mut runtime.navigation, middle);
        let next = survey_command(&runtime.registry, "next-unanswered");
        let previous = survey_command(&runtime.registry, "previous-unanswered");
        // The dispatch survey navigation had before the contract.
        let direct = |nav: &mut Navigation, forward: bool| {
            let resource = whole_file(&nav.app).unwrap();
            let source = text_of(&resource);
            let facts = survey_facts(source);
            let offset = point(&nav.app).unwrap();
            let from = question_at(source, &facts, offset)
                .map_or(offset, |index| facts.questions[index].start);
            let start = unanswered_from(&facts, from, forward).unwrap();
            // The line jump with reveal the survey landed through then.
            let line = source[..start].matches('\n').count() + 1;
            let target = crate::navigation_target::InitialTarget::Jump(
                crate::navigation_target::JumpTarget::Line(line),
            );
            nav.app.reveal_link_target(&target);
            let _ = nav.app.apply_initial_target(&target);
        };
        let contract = |runtime: &mut SessionRuntime, forward: bool| {
            let command = if forward { next } else { previous };
            crate::tui::commands::registered(runtime, command).unwrap();
        };
        // Warm both paths, and check they land on the same row.
        for arm in [0, 1] {
            for step in 0..DISPATCHES {
                if arm == 0 {
                    direct(&mut runtime.navigation, step % 2 == 0);
                } else {
                    contract(&mut runtime, step % 2 == 0);
                }
                if step == 0 {
                    assert_eq!(
                        point(&runtime.navigation.app),
                        Some(facts.questions[questions / 2].start),
                        "arm {arm} lands on the next question"
                    );
                }
            }
        }
        let mut ratios = Vec::new();
        let mut nulls = Vec::new();
        let mut per = [0f64; 3];
        let mut allocations = [0u64; 3];
        for round in 0..ROUNDS {
            let mut run = |arm: usize, runtime: &mut SessionRuntime| {
                let (_, phase) = sample(|| {
                    for step in 0..DISPATCHES {
                        if arm == 1 {
                            contract(runtime, step % 2 == 0);
                        } else {
                            direct(&mut runtime.navigation, step % 2 == 0);
                        }
                    }
                });
                allocations[arm] += phase.allocations;
                phase.instructions.expect("instruction counter") as f64 / DISPATCHES as f64
            };
            // Rotate the order so launch position balances across arms.
            let mut values = [0f64; 3];
            for offset in 0..3 {
                let arm = (round + offset) % 3;
                values[arm] = run(arm, &mut runtime);
            }
            for arm in 0..3 {
                per[arm] += values[arm] / ROUNDS as f64;
            }
            ratios.push((values[1] / values[0]).ln());
            nulls.push((values[2] / values[0]).ln());
        }
        let mean = |values: &[f64]| values.iter().sum::<f64>() / values.len() as f64;
        println!(
            "questions={questions} direct={:.0} contract={:.0} direct_aa={:.0} \
             instructions/dispatch; contract/direct={:.4} aa={:.4}; \
             extra={:.0}; allocations/dispatch direct={:.2} contract={:.2}",
            per[0],
            per[1],
            per[2],
            mean(&ratios).exp(),
            mean(&nulls).exp(),
            per[1] - per[0],
            allocations[0] as f64 / (ROUNDS * DISPATCHES) as f64,
            allocations[1] as f64 / (ROUNDS * DISPATCHES) as f64,
        );
    }
}

#[test]
fn a_titled_card_saves_only_the_physical_body() {
    let source = REGION_CARD.replace(
        "* Context\nFirst paragraph.",
        "* Context\n- [ ] First paragraph.",
    );
    let mut fixture = Fixture::new("titled-card-body", 100, &source);
    assert_eq!(
        fixture.runtime.navigation.toggle_buffer_mode(survey_mode()),
        Some(true)
    );
    let local = source.find("- [ ] First paragraph.").unwrap();
    let byte = fixture
        .runtime
        .navigation
        .app
        .buffer
        .prepared_document()
        .prepared_range(local..local)
        .start;
    land(&mut fixture.runtime.navigation, byte);
    assert_eq!(
        fixture
            .runtime
            .navigation
            .app
            .source_point()
            .unwrap()
            .byte(),
        byte
    );
    fixture.run("yes");
    fixture.drive();
    assert_eq!(
        fixture.text(),
        source.replace("- [ ] First paragraph.", "- [X] First paragraph. → yes"),
        "echo {:?}",
        fixture.runtime.navigation.app.echo_message.as_deref()
    );
}
