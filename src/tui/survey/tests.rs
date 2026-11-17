use super::*;
use crate::org_scan::survey_facts;
use crate::tui::quit_wait::{self, QuitWait};

const SURVEY: &str = "#+pere_survey: t\n\
* Closes [0/2]\n\
- [ ] C123: close as delivered? [[file:../C123/index.org][card]]\n\
- [ ] C108: close?\n  second line of C108 [[file:x.org][x]]\n  - [ ] nested sub-question\n\
* Parks [50%]\n\
- [X] C59: park? → other: keep only code-block styles\n\
- [ ] C60: park?\n";

pub(in crate::tui) fn answered(source: &str, index: usize, answer: Option<Answer>) -> String {
    edit(source, &survey_facts(source), index, answer.as_ref())
}

pub(in crate::tui) const THREE: &str =
    "#+pere_survey: t\n* Questions [0/3]\n- [ ] one\n- [ ] two\n- [ ] three\n";

struct Fixture {
    nav: Navigation,
    path: PathBuf,
    directory: PathBuf,
    size: ScreenSize,
    overlay: Overlay,
    pending: Option<PendingVisit>,
    /// The session's quit wait, over the survey alone.
    quit: QuitWait,
}
impl Fixture {
    fn new(name: &str, width: usize) -> Self {
        let directory = std::env::temp_dir().join(format!(
            "pere-survey-async-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join("survey.org");
        std::fs::write(&path, THREE).unwrap();
        let resource = ResourceData::from_file(THREE.as_bytes().to_vec(), None, &path);
        let document =
            OutlineDocument::from_resource(&crate::mode::ORG_MODE, resource, &path).unwrap();
        let app = App::from_document(&document, &path, width, 30);
        let mut nav = Navigation::new(app, None, false, path.clone());
        land(&mut nav.app, THREE, survey_facts(THREE).questions[0].start);
        Self {
            nav,
            path,
            directory,
            size: ScreenSize { width, height: 30 },
            overlay: Overlay::None,
            pending: None,
            quit: QuitWait::default(),
        }
    }
    fn block_first(&mut self, failure: bool) -> std::sync::mpsc::Sender<()> {
        block_first(&mut self.nav, failure)
    }
    /// Settle the survey pipeline; true when a waiting quit exits.
    fn drive(&mut self) -> bool {
        let until = Instant::now() + Duration::from_secs(10);
        let mut quit = false;
        loop {
            quit |= self.poll(Instant::now()).1;
            if let Some(update) = self.nav.poll_visit(&mut self.pending, self.size) {
                match update {
                    super::super::navigation::VisitUpdate::Reloaded { installed } => {
                        assert!(installed);
                        after_reload(&mut self.nav);
                    }
                    super::super::navigation::VisitUpdate::Retrying { .. } => {}
                    _ => panic!("unexpected survey reload outcome"),
                }
            }
            if (!busy(&self.nav) && self.nav.survey.queued.is_empty())
                || self.nav.survey.prompt_origin.is_some()
            {
                quit |= self.poll(Instant::now()).1;
                return quit;
            }
            assert!(Instant::now() < until, "survey pipeline did not settle");
            std::thread::yield_now();
        }
    }
    /// The survey's collection, then the quit wait's, as one session turn
    /// runs them: whether it redraws and whether a waiting quit exits.
    fn poll(&mut self, now: Instant) -> (bool, bool) {
        let redraw = poll(
            &mut self.nav,
            &mut self.overlay,
            self.size,
            &mut self.pending,
        );
        let quit = self.quit.deadline().is_some()
            && quit_step(&mut self.nav, |nav| {
                self.quit.poll(&mut [&mut nav.survey], now)
            });
        (redraw, quit)
    }
    fn request_quit(&mut self, now: Instant) -> bool {
        quit_step(&mut self.nav, |nav| {
            self.quit
                .request(&mut [&mut nav.survey], now, crate::pick::Outcome::Cancelled)
        })
    }
    fn external_quit(&mut self, now: Instant) -> bool {
        quit_step(&mut self.nav, |nav| {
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
pub(in crate::tui) fn block_first(
    nav: &mut Navigation,
    failure: bool,
) -> std::sync::mpsc::Sender<()> {
    let (release, wait) = std::sync::mpsc::channel();
    let (entered, entering) = std::sync::mpsc::channel();
    let question = survey_facts(THREE).questions[0].start;
    save_with(
        nav,
        question,
        Some(Answer::Yes),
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
        let mut fixture = Fixture::new("fifo", width);
        let release = fixture.block_first(false);
        run(&mut fixture.nav, Command::SurveyNo);
        run(&mut fixture.nav, Command::SurveyYes);
        assert_eq!(fixture.text(), THREE, "the worker is still held");
        assert_eq!(fixture.nav.app.buffer.resource().text().unwrap(), THREE);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..32 {
                assert_eq!(fixture.poll(Instant::now()), (false, false));
            }
        });
        assert_eq!(allocations, 0);
        fixture.nav.app.reflow(width, 28);
        assert!(!fixture.request_quit(Instant::now()));
        assert!(
            fixture
                .nav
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
        assert_eq!(fixture.nav.app.buffer.resource().text().unwrap(), expected);
        let facts = survey_facts(&expected);
        assert_eq!(tally(&facts), (3, 3));
        assert!(expected.contains("[3/3]"));
        assert_eq!(
            question_at(&expected, &facts, point_offset(&fixture.nav.app).unwrap()),
            Some(2)
        );
        assert!(fixture.nav.survey.writing.is_none());
        assert_eq!(lighter(&fixture.nav).as_deref(), Some("Survey 3/3"));
        fixture.poll(Instant::now());
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..32 {
                assert!(!super::pending(&fixture.nav));
                assert_eq!(fixture.poll(Instant::now()), (false, false));
            }
        });
        assert_eq!(allocations, 0);
    }
}

#[test]
fn quit_timeout_keeps_the_write_and_viewer_alive_then_collects_the_commit() {
    let mut fixture = Fixture::new("timeout", 100);
    let release = fixture.block_first(false);
    let now = Instant::now();
    assert!(!fixture.request_quit(now));
    assert!(!fixture.poll(now + Duration::from_secs(2)).1);
    assert!(fixture.nav.survey.writing.is_some());
    assert!(
        fixture
            .nav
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
            .nav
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
    let mut fixture = Fixture::new("deadline-edge", 100);
    let release = fixture.block_first(false);
    let now = Instant::now();
    assert!(!fixture.request_quit(now));
    let due = fixture.quit.deadline().unwrap();
    assert_eq!(due, now + quit_wait::BOUND);
    release.send(()).unwrap();
    // Collect the write and its reload with the quit's clock held before
    // the deadline.
    let until = Instant::now() + Duration::from_secs(10);
    while busy(&fixture.nav) {
        poll(
            &mut fixture.nav,
            &mut fixture.overlay,
            fixture.size,
            &mut fixture.pending,
        );
        if let Some(super::super::navigation::VisitUpdate::Reloaded { installed }) =
            fixture.nav.poll_visit(&mut fixture.pending, fixture.size)
        {
            assert!(installed);
            after_reload(&mut fixture.nav);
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
    let mut fixture = Fixture::new("failure", 100);
    let release = fixture.block_first(true);
    for command in [
        Command::SurveyNo,
        Command::SurveyNextUnanswered,
        Command::SurveyOther,
    ] {
        run(&mut fixture.nav, command);
    }
    let next = survey_facts(THREE).questions[1].start;
    land(&mut fixture.nav.app, THREE, next);
    let before = point_offset(&fixture.nav.app);
    assert!(!fixture.request_quit(Instant::now()));
    assert!(
        !file_change_is_news(&fixture.nav),
        "the write in flight is ours"
    );
    release.send(()).unwrap();
    assert!(!fixture.drive());
    assert!(
        !file_change_is_news(&fixture.nav),
        "the failure notice stays"
    );
    input_started(&mut fixture.nav);
    assert!(file_change_is_news(&fixture.nav));
    assert_eq!(fixture.text(), THREE);
    assert_eq!(point_offset(&fixture.nav.app), before);
    let message = fixture.nav.app.echo_message.as_deref().unwrap();
    assert!(message.contains("write failed"), "{message}");
    assert!(message.contains("2 answers discarded"), "{message}");
    assert!(fixture.nav.survey.queued.is_empty());
    assert!(fixture.quit.deadline().is_none());
    let detail = take_diagnostic(&mut fixture.nav).unwrap();
    assert!(detail.contains("2 answers discarded (3 commands)"));
    assert!(detail.contains("injected write failure"));
}

#[test]
fn full_queue_refuses_overflow_and_reports_every_discarded_answer() {
    let mut fixture = Fixture::new("overflow", 100);
    let release = fixture.block_first(true);
    for _ in 0..MAX_QUEUED + 1 {
        run(&mut fixture.nav, Command::SurveyYes);
    }
    assert_eq!(fixture.nav.survey.queued.len(), MAX_QUEUED);
    assert!(
        fixture
            .nav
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
            .nav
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
        let mut fixture = Fixture::new("origin", 100);
        let release = fixture.block_first(false);
        run(&mut fixture.nav, Command::SurveyNo);
        if change == 1 {
            run(&mut fixture.nav, Command::SurveyMode);
        } else if change == 2 {
            fixture.nav.displayed_identity = Some(
                super::super::buffer_store::ProviderIdentity::provisional(fixture.nav.key().into()),
            );
        } else {
            fixture.nav.app = App::new("* Another buffer\n", Path::new("another.org"), 100, 30);
        }
        let resource = fixture.nav.app.buffer.resource().clone();
        release.send(()).unwrap();
        fixture.drive();
        assert_eq!(fixture.text(), answered(THREE, 0, Some(Answer::Yes)));
        assert!(Arc::ptr_eq(&resource, fixture.nav.app.buffer.resource()));
        assert!(fixture.nav.survey.queued.is_empty());
    }
}

#[test]
fn queued_navigation_and_other_prompt_preserve_fifo_and_prompt_identity() {
    let mut fixture = Fixture::new("other", 100);
    let release = fixture.block_first(false);
    for command in [
        Command::SurveyNextUnanswered,
        Command::SurveyPreviousUnanswered,
        Command::SurveyNo,
        Command::SurveyOther,
    ] {
        run(&mut fixture.nav, command);
    }
    release.send(()).unwrap();
    fixture.drive();
    let prompt = fixture.overlay.take_text_prompt().unwrap();
    assert_eq!(tally(&survey_facts(&fixture.text())), (2, 3));
    TextPrompt::close(&mut fixture.nav.app, &mut fixture.nav.source_view);
    prompt_accepted(
        &mut fixture.nav,
        prompt.purpose,
        "maybe",
        fixture.size,
        &mut fixture.pending,
    );
    fixture.drive();
    assert!(fixture.text().contains("three → other: maybe"));
    let Outcome::Prompt(prompt) = run(&mut fixture.nav, Command::SurveyOther) else {
        panic!("other prompt");
    };
    fixture.nav.app = App::new("* Replacement\n", Path::new("replacement.org"), 100, 30);
    prompt_accepted(
        &mut fixture.nav,
        prompt.purpose,
        "wrong",
        fixture.size,
        &mut fixture.pending,
    );
    assert!(fixture.nav.survey.writing.is_none());
    assert!(!fixture.text().contains("wrong"));
}

#[test]
fn changed_disk_refuses_the_write_marks_stale_and_reports_zero_discards() {
    let mut fixture = Fixture::new("conflict", 100);
    let release = fixture.block_first(false);
    std::fs::write(&fixture.path, "external edit").unwrap();
    release.send(()).unwrap();
    fixture.drive();
    assert_eq!(fixture.text(), "external edit");
    assert_eq!(fixture.nav.app.buffer.resource().text().unwrap(), THREE);
    assert!(fixture.nav.app.buffer.resource().stale());
    let message = fixture.nav.app.echo_message.as_deref().unwrap();
    assert!(
        message.starts_with("Survey write failed; 0 answers discarded"),
        "{message}"
    );
}

#[test]
fn committed_save_reload_failure_is_not_a_failed_or_repeated_write() {
    let mut fixture = Fixture::new("reload-failure", 100);
    let release = fixture.block_first(false);
    run(&mut fixture.nav, Command::SurveyNo);
    assert!(!fixture.request_quit(Instant::now()));
    release.send(()).unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    while fixture.nav.survey.landing.is_none() {
        assert!(!fixture.poll(Instant::now()).1);
        assert!(Instant::now() < until);
        std::thread::yield_now();
    }
    reload_failed(&mut fixture.nav, "injected reload failure");
    fixture.pending = None;
    assert!(!fixture.poll(Instant::now()).1);
    assert_eq!(fixture.text(), answered(THREE, 0, Some(Answer::Yes)));
    assert_eq!(fixture.nav.app.buffer.resource().text().unwrap(), THREE);
    assert!(fixture.nav.survey.queued.is_empty());
    assert!(fixture.quit.deadline().is_none());
    let message = fixture.nav.app.echo_message.as_deref().unwrap();
    assert!(
        message.starts_with("Saved; reload failed; 1 answer discarded"),
        "{message}"
    );
    assert!(!message.contains("write failed"));
}

#[test]
fn cancelling_other_resumes_queued_answers_and_clear_uses_the_same_worker() {
    let mut fixture = Fixture::new("cancel-other", 100);
    let release = fixture.block_first(false);
    for command in [Command::SurveyOther, Command::SurveyYes] {
        run(&mut fixture.nav, command);
    }
    release.send(()).unwrap();
    fixture.drive();
    let prompt = fixture.overlay.take_text_prompt().unwrap();
    prompt_cancelled(&mut fixture.nav, prompt.purpose);
    TextPrompt::close(&mut fixture.nav.app, &mut fixture.nav.source_view);
    fixture.drive();
    let expected = answered(THREE, 0, Some(Answer::Yes));
    let expected = answered(&expected, 1, Some(Answer::Yes));
    assert_eq!(fixture.text(), expected);
    let first = survey_facts(&expected).questions[0].start;
    land(&mut fixture.nav.app, &expected, first);
    run(&mut fixture.nav, Command::SurveyClear);
    fixture.drive();
    assert_eq!(fixture.text(), answered(&expected, 0, None));
}

#[test]
fn guarded_worker_failures_preserve_bytes_and_only_remove_owned_temporaries() {
    let fixture = Fixture::new("faults", 100);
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
    use crate::mode::{LOG_MODE, ORG_MODE};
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
        assert!(support.readable);
        assert_eq!(support.writable, writable);
        assert_eq!(allocations, 0);
        let navigation = Navigation::new(
            App::from_document(&document, path, 100, 30),
            None,
            false,
            path.to_owned(),
        );
        let live = super::support(&navigation);
        assert!(live.readable);
        assert_eq!(live.writable, writable);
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
        assert!(!Support::for_document(&LOG_MODE, &document, &resource).readable);
        let expanded = OutlineDocument::from_prepared(
            &ORG_MODE,
            resource.clone(),
            "* Included question\n- [ ] Answer\n".to_owned().into(),
            Default::default(),
        );
        assert!(!Support::for_document(&ORG_MODE, &expanded, &resource).readable);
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
        assert!(!Support::for_document(&ORG_MODE, &document.section(0..4), &resource).readable);
    }
}

#[test]
fn questions_are_checkbox_items_with_their_own_text_end() {
    let facts = survey_facts(SURVEY);
    let starts: Vec<_> = facts
        .questions
        .iter()
        .map(|q| SURVEY[q.start..].lines().next().unwrap())
        .collect();
    assert_eq!(
        starts,
        [
            "- [ ] C123: close as delivered? [[file:../C123/index.org][card]]",
            "- [ ] C108: close?",
            "  - [ ] nested sub-question",
            "- [X] C59: park? → other: keep only code-block styles",
            "- [ ] C60: park?",
        ]
    );
    let ends: Vec<_> = facts
        .questions
        .iter()
        .map(|q| SURVEY[..q.own_end].lines().last().unwrap())
        .collect();
    assert_eq!(ends[1], "  second line of C108 [[file:x.org][x]]");
    assert_eq!(ends[2], "  - [ ] nested sub-question");
    assert_eq!(facts.cookies.len(), 2);
    assert!(crate::org_scan::survey_keyword(SURVEY));
    assert!(!crate::org_scan::survey_keyword("* H\n#+pere_survey: t\n"));
}

#[test]
fn item_at_point_is_the_innermost_else_the_next_on_the_line() {
    let facts = survey_facts(SURVEY);
    let at = |text: &str| question_at(SURVEY, &facts, SURVEY.find(text).unwrap());
    assert_eq!(at("C123"), Some(0));
    assert_eq!(at("second line"), Some(1));
    assert_eq!(at("nested"), Some(2));
    assert_eq!(at("C60"), Some(4));
    // A heading line holds no question and none starts on it.
    assert_eq!(at("Closes"), None);
    // Point at the start of an item's line, before its bullet.
    let line = SURVEY.find("  - [ ] nested").unwrap();
    assert_eq!(question_at(SURVEY, &facts, line), Some(2));
}

#[test]
fn answering_ticks_marks_and_updates_the_cookie() {
    let text = answered(SURVEY, 0, Some(Answer::Yes));
    assert!(text.contains(
        "* Closes [1/3]\n- [X] C123: close as delivered? [[file:../C123/index.org][card]] → yes\n"
    ));
    let text = answered(&text, 0, Some(Answer::No));
    assert!(text.contains("[[file:../C123/index.org][card]] → no\n"));
    assert!(!text.contains("→ yes"));
    assert!(text.contains("* Closes [1/3]\n"));
}

#[test]
fn multi_line_and_nested_items_mark_their_own_last_line() {
    let text = answered(SURVEY, 1, Some(Answer::Other("later".into())));
    assert!(text.contains(
        "- [X] C108: close?\n  second line of C108 [[file:x.org][x]] → other: later\n  - [ ] nested sub-question\n"
    ));
    let text = answered(&text, 2, Some(Answer::Yes));
    assert!(text.contains("  - [X] nested sub-question → yes\n* Parks"));
    assert!(text.contains("* Closes [2/3]\n"));
}

#[test]
fn clearing_restores_the_box_and_removes_the_marker() {
    let text = answered(SURVEY, 3, None);
    assert!(text.contains("* Parks [0%]\n- [ ] C59: park?\n- [ ] C60: park?\n"));
    let index = 3;
    assert_eq!(
        other_text(SURVEY, &survey_facts(SURVEY), index),
        "keep only code-block styles"
    );
    let again = answered(&text, 3, Some(Answer::Yes));
    assert!(again.contains("* Parks [50%]\n- [X] C59: park? → yes\n"));
}

#[test]
fn landing_goes_to_the_next_unanswered_question() {
    let text = answered(SURVEY, 0, Some(Answer::Yes));
    let facts = survey_facts(&text);
    let start = facts.questions[0].start;
    assert_eq!(landing_after(&facts, start), facts.questions[1].start);
    assert_eq!(
        unanswered_from(&facts, facts.questions[2].start, true),
        Some(facts.questions[4].start)
    );
    assert_eq!(
        unanswered_from(&facts, facts.questions[1].start, false),
        None
    );
    assert_eq!(tally(&facts), (2, 5));
}

#[test]
fn other_text_is_one_line() {
    assert_eq!(one_line("  keep\nthis\tone "), "keep this one");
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

/// Survey answers through the command path and the worker write the bytes
/// recorded before the answers moved onto the effect contract (C1262): a
/// fraction and a percent cookie, a multi-line and a nested question, and an
/// earlier other answer that a new one replaces. Point lands on the same
/// line after each answer and each move to an unanswered question.
#[test]
fn answers_write_the_bytes_recorded_before_the_effect_contract() {
    use crate::tui::frame_state::session_around;
    let directory = std::env::temp_dir().join(format!(
        "pere-survey-bytes-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir(&directory).unwrap();
    let path = directory.join("survey.org");
    std::fs::write(&path, SURVEY).unwrap();
    let resource = ResourceData::from_file(SURVEY.as_bytes().to_vec(), None, &path);
    let document = OutlineDocument::from_resource(&crate::mode::ORG_MODE, resource, &path).unwrap();
    let app = App::from_document(&document, &path, 100, 30);
    let nav = Navigation::new(app, None, false, path.clone());
    let mut runtime = session_around(nav, directory.clone(), 100, 40);
    let size = runtime.frame.display.requested;
    let mut pending = None;
    let settle = |runtime: &mut crate::tui::frame_state::SessionRuntime,
                  pending: &mut Option<PendingVisit>| {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            runtime.poll_survey(pending);
            if let Some(update) = runtime.navigation.poll_visit(pending, size) {
                match update {
                    super::super::navigation::VisitUpdate::Reloaded { installed } => {
                        assert!(installed);
                        after_reload(&mut runtime.navigation);
                    }
                    super::super::navigation::VisitUpdate::Retrying { .. } => {}
                    _ => panic!("unexpected survey reload outcome"),
                }
            }
            if !busy(&runtime.navigation) && runtime.navigation.survey.queued.is_empty() {
                runtime.poll_survey(pending);
                return;
            }
            assert!(Instant::now() < until, "survey pipeline did not settle");
            std::thread::yield_now();
        }
    };
    let mut written = Vec::new();
    for (question, name, other) in [
        (0, "core/survey-yes", None),
        (2, "core/survey-no", None),
        (0, "core/survey-next-unanswered", None),
        (3, "core/survey-other", Some("keep all\n  styles ")),
        (0, "core/survey-clear", None),
        (4, "core/survey-yes", None),
        (1, "core/survey-other", Some("later")),
        (0, "core/survey-next-unanswered", None),
        (4, "core/survey-previous-unanswered", None),
    ] {
        let text = std::fs::read_to_string(&path).unwrap();
        land(
            &mut runtime.navigation.app,
            &text,
            survey_facts(&text).questions[question].start,
        );
        let command = runtime.registry.lookup(name).unwrap();
        let route = crate::tui::keymap::registry::route(command).unwrap();
        route(&mut runtime, command).unwrap();
        if let Some(answer) = other {
            let prompt = runtime.frame.input.overlay.take_text_prompt().unwrap();
            TextPrompt::close(
                &mut runtime.navigation.app,
                &mut runtime.navigation.source_view,
            );
            prompt_accepted(
                &mut runtime.navigation,
                prompt.purpose,
                answer,
                size,
                &mut pending,
            );
        }
        settle(&mut runtime, &mut pending);
        let text = std::fs::read_to_string(&path).unwrap();
        let point = runtime.navigation.app.editor_origin().unwrap().offset;
        let line = text[..point].matches('\n').count() + 1;
        written.push((text, line));
    }
    std::fs::remove_dir_all(&directory).unwrap();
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
    assert!(matches!(runtime.request_user_quit(now), Turn::Redraw));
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

/// C1252's measurement: survey navigation's landing through the effect
/// contract (a `MovePoint` in the reused effect buffer, validated and
/// applied by the shared applier) against the direct call to [`land`], on
/// the UI thread. The question scan both paths share is left out, so the
/// ratio overstates the contract's share of a whole command. Run pinned:
/// `taskset -c CORE target/.../peregrine-* --ignored --exact
/// tui::survey::tests::navigation_contract_cost --nocapture`.
#[test]
#[ignore = "instruction measurement; run pinned by hand"]
fn navigation_contract_cost() {
    use crate::directory::profile_harness::sample;
    use crate::tui::buffer::CommandEffects;
    use pere_core::command_effect::{Effect, Effects};
    const DISPATCHES: usize = 200;
    const ROUNDS: usize = 9;
    for questions in [5, 200] {
        let mut source = format!("#+pere_survey: t\n* Questions [0/{questions}]\n");
        for index in 0..questions {
            source.push_str(&format!("- [ ] question {index}\n"));
        }
        let path = std::env::temp_dir().join(format!("pere-c1252-{questions}.org"));
        let resource = ResourceData::from_file(source.clone().into_bytes(), None, &path);
        let document =
            OutlineDocument::from_resource(&crate::mode::ORG_MODE, resource, &path).unwrap();
        let mut app = App::from_document(&document, &path, 100, 30);
        let facts = survey_facts(&source);
        let middle = questions / 2;
        let targets = [
            facts.questions[middle - 1].start,
            facts.questions[middle].start,
        ];
        let line_start = |offset: usize| source[..offset].rfind('\n').map_or(0, |at| at + 1);
        let mut effects = Effects::default();
        let direct = |app: &mut App| {
            for step in 0..DISPATCHES {
                land(app, &source, targets[step % 2]);
            }
        };
        let mut contract = |app: &mut App| {
            for step in 0..DISPATCHES {
                effects.clear();
                effects.move_point(line_start(targets[step % 2]), false, false);
                let valid = effects.effects.iter().all(|effect| match *effect {
                    Effect::MovePoint { byte, .. } => app.command_accepts_byte(byte as usize),
                    _ => false,
                });
                assert!(valid);
                crate::tui::commands::effects::apply_to_view(app, &effects);
            }
        };
        // Warm both paths, and check they land on the same row.
        direct(&mut app);
        let direct_row = app.cursor;
        contract(&mut app);
        assert_eq!(app.cursor, direct_row, "both arms land on the same row");
        let mut ratios = Vec::new();
        let mut nulls = Vec::new();
        let mut per = [0f64; 3];
        let mut allocations = [0u64; 3];
        for round in 0..ROUNDS {
            let mut run = |arm: usize, app: &mut App| {
                let (_, phase) = if arm == 1 {
                    sample(|| contract(app))
                } else {
                    sample(|| direct(app))
                };
                allocations[arm] += phase.allocations;
                phase.instructions.expect("instruction counter") as f64 / DISPATCHES as f64
            };
            // Rotate the order so launch position balances across arms.
            let mut values = [0f64; 3];
            for offset in 0..3 {
                let arm = (round + offset) % 3;
                values[arm] = run(arm, &mut app);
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
